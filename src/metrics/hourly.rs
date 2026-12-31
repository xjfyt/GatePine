//! Optional, fixed-cardinality history. Only the maintenance thread touches
//! storage. There is no channel, branch, or counter on the request path.
use super::{Histogram, MINUTE_US, MINUTES, Metrics, Traffic, lock, timestamp, unix_us};
use arc_swap::ArcSwap;
use serde::Serialize;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};
use tokio::sync::oneshot;

mod store;
#[cfg(test)]
mod tests;

pub(crate) const MAX_HOURS: u16 = 744;
const HOUR_US: u64 = 60 * MINUTE_US;

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    enabled: bool,
    retention_hours: u16,
    status: &'static str,
    updated_at: Option<String>,
    write_failures: u64,
    dropped_minutes: u64,
    clock_skews: u64,
}

impl Status {
    fn new(hours: u16) -> Self {
        Self {
            enabled: hours > 0,
            retention_hours: hours,
            status: if hours == 0 { "disabled" } else { "starting" },
            updated_at: None,
            write_failures: 0,
            dropped_minutes: 0,
            clock_skews: 0,
        }
    }

    fn fail(&mut self) {
        if self.status != "degraded" {
            tracing::warn!("hourly metrics unavailable, forwarding unaffected");
        }
        self.status = "degraded";
        self.write_failures = self.write_failures.saturating_add(1);
    }
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
struct Summary {
    requests: u64,
    errors: u64,
    bytes_in: u64,
    bytes_out: u64,
    http_samples: u64,
    http_avg_ms: Option<f64>,
    http_p95_ms: Option<f64>,
    http_p99_ms: Option<f64>,
}

#[derive(Clone, Copy)]
struct Projection {
    hour: u64,
    observed: u32,
    complete: u32,
    summary: Summary,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    time: String,
    state: &'static str,
    observed_minutes: u32,
    complete_minutes: u32,
    summary: Option<Summary>,
}

#[derive(Serialize)]
pub(crate) struct Report {
    #[serde(flatten)]
    status: Status,
    series: Vec<Row>,
}

#[derive(Clone)]
struct Snapshot {
    status: Status,
    data: Arc<[Projection]>,
}

impl Snapshot {
    fn report(&self, hours: u16, now: u64) -> Report {
        let size = hours.min(self.status.retention_hours);
        let mut series = Vec::with_capacity(usize::from(size));
        if self.status.updated_at.is_some() {
            let last = now / HOUR_US;
            let first = (last + 1).saturating_sub(size.into());
            let mut data = self.data.iter().skip_while(|v| v.hour < first).peekable();
            for hour in first..=last {
                let item = data.next_if(|v| v.hour == hour);
                let complete_minutes = item.map_or(0, |v| v.complete);
                series.push(Row {
                    time: timestamp(hour * HOUR_US),
                    state: match item {
                        None => "missing",
                        Some(_) if complete_minutes == 60 => "complete",
                        Some(_) => "partial",
                    },
                    observed_minutes: item.map_or(0, |v| v.observed),
                    complete_minutes,
                    summary: item.map(|v| v.summary),
                });
            }
        }
        Report {
            status: self.status.clone(),
            series,
        }
    }
}

#[derive(Clone)]
pub(crate) struct Reader(Option<Arc<ArcSwap<Snapshot>>>);

impl Reader {
    pub(crate) fn status(&self) -> Option<Status> {
        self.0.as_ref().map(|state| state.load().status.clone())
    }

    pub(crate) fn report(&self, hours: u16) -> Report {
        match &self.0 {
            Some(state) => state.load().report(hours, unix_us()),
            None => Report {
                status: Status::new(0),
                series: vec![],
            },
        }
    }
}

pub(crate) struct Job(Option<(mpsc::SyncSender<()>, oneshot::Receiver<()>)>);

impl Job {
    pub(crate) async fn finish(self) {
        if let Some((stop, done)) = self.0 {
            drop(stop);
            if !matches!(
                tokio::time::timeout(Duration::from_secs(1), done).await,
                Ok(Ok(()))
            ) {
                tracing::warn!("hourly metrics did not confirm shutdown");
            }
        }
    }
}

pub(crate) fn start(data: &Path, metrics: Arc<Metrics>, hours: u16) -> (Reader, Job) {
    if hours == 0 {
        return (Reader(None), Job(None));
    }
    let state = Arc::new(ArcSwap::from_pointee(Snapshot {
        status: Status::new(hours),
        data: Arc::from([]),
    }));
    let output = state.clone();
    let (stop, stopped) = mpsc::sync_channel(0);
    let (done, closed) = oneshot::channel();
    let path = data.join("metrics-hourly.db");
    let worker = std::thread::Builder::new()
        .name("gatepine-hourly".into())
        .spawn(move || {
            let mut writer = Writer::new(&metrics, hours);
            loop {
                let observed = unix_us();
                writer.update(&path, &metrics, &output, observed, Instant::now(), false);
                // Closing the channel is the only signal, including early returns
                // in main. A hung filesystem cannot stall the async runtime's exit.
                let now = unix_us();
                let remaining = if now / MINUTE_US == observed / MINUTE_US {
                    Duration::from_micros(MINUTE_US - now % MINUTE_US)
                } else {
                    Duration::ZERO // startup or a slow transaction crossed the boundary
                };
                if !matches!(
                    stopped.recv_timeout(remaining),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ) {
                    writer.update(&path, &metrics, &output, unix_us(), Instant::now(), true);
                    break;
                }
            }
            drop(writer);
            let _ = done.send(());
        });
    let job = match worker {
        Ok(_) => Job(Some((stop, closed))),
        Err(_) => {
            let mut s = (**state.load()).clone();
            s.status.fail();
            state.store(Arc::new(s));
            Job(None)
        }
    };
    (Reader(Some(state)), job)
}

#[derive(Default)]
struct Hour {
    hour: u64,
    observed: u64,
    complete: u64,
    traffic: Traffic,
    http: Histogram,
    // Never written to disk. Each pending minute is counted at most once.
    pending: u64,
}

impl Hour {
    fn projection(&self) -> Projection {
        let latency = self.http;
        let samples = latency.count();
        Projection {
            hour: self.hour,
            observed: self.observed.count_ones(),
            complete: self.complete.count_ones(),
            summary: Summary {
                requests: self.traffic.requests,
                errors: self.traffic.errors,
                bytes_in: self.traffic.bytes_in,
                bytes_out: self.traffic.bytes_out,
                http_samples: samples,
                http_avg_ms: (samples > 0).then(|| latency.mean_ms()),
                http_p95_ms: (samples > 0).then(|| latency.percentile_ms(95)),
                http_p99_ms: (samples > 0).then(|| latency.percentile_ms(99)),
            },
        }
    }
}

struct Writer {
    status: Status,
    rows: VecDeque<Hour>,
    database: Option<store::Database>,
    next: u64,
    partial: u64,
    previous: (u64, Instant),
}

impl Writer {
    fn new(metrics: &Metrics, hours: u16) -> Self {
        let next = metrics.started_at_us / MINUTE_US;
        Self {
            status: Status::new(hours),
            rows: VecDeque::with_capacity(hours.into()),
            database: None,
            next,
            partial: next,
            previous: (metrics.started_at_us, metrics.started),
        }
    }

    fn update(
        &mut self,
        path: &Path,
        metrics: &Metrics,
        output: &ArcSwap<Snapshot>,
        now: u64,
        monotonic: Instant,
        final_flush: bool,
    ) {
        let mut snapshot = (**output.load()).clone();
        match self.flush(path, metrics, now, monotonic, final_flush) {
            Ok(()) => {
                self.status.status = "ready";
                self.status.updated_at = Some(timestamp(now));
                snapshot.data = self.rows.iter().map(Hour::projection).collect();
            }
            Err(_) => {
                self.status.fail();
                if final_flush {
                    let lost = self
                        .rows
                        .iter()
                        .map(|r| u64::from(r.pending.count_ones()))
                        .sum::<u64>()
                        + (now / MINUTE_US + 1).saturating_sub(self.next);
                    self.status.dropped_minutes = self.status.dropped_minutes.saturating_add(lost);
                    tracing::warn!(
                        dropped_minutes = self.status.dropped_minutes,
                        "hourly history shutdown write failed"
                    );
                }
            }
        }
        snapshot.status = self.status.clone();
        output.store(Arc::new(snapshot));
    }

    fn flush(
        &mut self,
        path: &Path,
        metrics: &Metrics,
        now: u64,
        monotonic: Instant,
        final_flush: bool,
    ) -> anyhow::Result<()> {
        let current = now / MINUTE_US;
        let first = (now / HOUR_US + 1).saturating_sub(self.status.retention_hours.into());
        let expected = self.previous.0.saturating_add(
            monotonic
                .saturating_duration_since(self.previous.1)
                .as_micros() as u64,
        );
        let skew = expected.abs_diff(now) >= MINUTE_US / 2;
        self.previous = (now, monotonic);
        if skew {
            self.status.clock_skews = self.status.clock_skews.saturating_add(1);
            self.partial = self.next.max(current);
        }
        // A wall clock rollback must never replay a minute already merged.
        anyhow::ensure!(current >= self.next, "clock rollback");
        // Once the active minute can occupy a slot, only 59 complete minutes
        // are guaranteed to survive. Do not manufacture zeros for older ones.
        let available = current.saturating_sub(MINUTES as u64 - 1);
        let oldest = available.max(first * 60);
        if self.next < available && !skew {
            self.status.dropped_minutes = self
                .status
                .dropped_minutes
                .saturating_add(available - self.next);
        }
        let previous = self.next;
        self.next = self.next.max(oldest);
        if self.database.is_none() {
            let (database, rows) = store::Database::open(path, first, current / 60)?;
            self.database = Some(database);
            self.rows.extend(rows);
        }
        while self.rows.front().is_some_and(|row| row.hour < first) {
            let row = self.rows.pop_front().unwrap();
            self.status.dropped_minutes = self
                .status
                .dropped_minutes
                .saturating_add(u64::from(row.pending.count_ones()));
        }
        let end = current + u64::from(final_flush);
        for epoch in self.next..end {
            let (traffic, http) = read_minute(metrics, epoch);
            if skew
                && epoch != current
                && epoch != previous
                && traffic.requests == 0
                && traffic.bytes_in == 0
                && traffic.bytes_out == 0
            {
                continue;
            }
            let hour = epoch / 60;
            // A delayed startup after a wall-clock rollback can recover
            // a persisted hour newer than the first minute still in memory.
            let index = self
                .rows
                .binary_search_by_key(&hour, |row| row.hour)
                .unwrap_or_else(|index| {
                    self.rows.insert(
                        index,
                        Hour {
                            hour,
                            ..Hour::default()
                        },
                    );
                    index
                });
            let row = &mut self.rows[index];
            let bit = 1 << (epoch % 60);
            row.observed |= bit;
            row.pending |= bit;
            if epoch != self.partial && epoch != current && !skew {
                row.complete |= bit;
            }
            row.traffic.add(traffic);
            row.http.merge(http);
        }
        self.next = end;
        self.database
            .as_mut()
            .unwrap()
            .save(path, first, &self.rows)?;
        for row in &mut self.rows {
            row.pending = 0;
        }
        Ok(())
    }
}

fn read_minute(metrics: &Metrics, epoch: u64) -> (Traffic, Histogram) {
    let mut traffic = Traffic::default();
    let mut http = Histogram::default();
    for worker in &metrics.shards {
        let sample = {
            let guard = lock(&worker.0);
            let minute = &guard.minutes[epoch as usize % MINUTES];
            (minute.epoch == epoch).then_some((minute.traffic, minute.latency.http))
        };
        if let Some((delta, latency)) = sample {
            traffic.add(delta);
            http.merge(latency);
        }
    }
    (traffic, http)
}
