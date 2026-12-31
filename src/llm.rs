//! Optional HTTP response accounting for services explicitly marked as LLM.
//! Observation is best-effort. Only numeric totals survive the response.
use http::{HeaderMap, header};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

#[cfg(test)]
mod tests;
mod usage;

const SERVICES: usize = 256;
const OBSERVERS: usize = 128;
const OTHER: &str = "<other>";

struct Slots(Arc<Semaphore>);
impl Default for Slots {
    fn default() -> Self {
        Self(Arc::new(Semaphore::new(OBSERVERS)))
    }
}

#[derive(Default)]
pub struct Registry {
    counters: Mutex<Counters>,
    slots: Slots,
}

// Updating both levels under one lock gives a coherent snapshot and a real
// simultaneous high water mark. Summing service peaks would overstate demand.
#[derive(Default, Clone)]
struct Counters {
    all: Totals,
    by_service: BTreeMap<String, Box<Totals>>,
}

// Include multi-minute streams and an overflow bucket. All samples are
// bounded counters; no per-request vectors or prompt content are retained.
const UPPER_MS: [u64; 31] = [
    1, 2, 5, 10, 20, 35, 50, 75, 100, 150, 200, 300, 400, 500, 750, 1_000, 1_500, 2_000, 3_000,
    5_000, 7_500, 10_000, 15_000, 30_000, 60_000, 90_000, 120_000, 180_000, 300_000, 600_000,
    1_800_000,
];

#[derive(Default, Clone)]
struct Latency {
    buckets: [u64; UPPER_MS.len() + 1],
    samples: u64,
    sum_ns: u128,
    max_us: u64,
}

impl Latency {
    fn observe(&mut self, elapsed: Duration) {
        let ns = elapsed.as_nanos();
        let us = ns.div_ceil(1_000).min(u128::from(u64::MAX)) as u64;
        let bucket = UPPER_MS.partition_point(|&ms| ms * 1_000 < us);
        self.buckets[bucket] = self.buckets[bucket].saturating_add(1);
        self.samples = self.samples.saturating_add(1);
        self.sum_ns = self.sum_ns.saturating_add(ns);
        self.max_us = self.max_us.max(us);
    }

    fn mean_ms(&self) -> Option<f64> {
        (self.samples > 0).then(|| self.sum_ns as f64 / self.samples as f64 / 1e6)
    }

    fn percentile_ms(&self, rank: u8) -> Option<f64> {
        if self.samples == 0 {
            return None;
        }
        let mut remaining = (u128::from(self.samples) * u128::from(rank)).div_ceil(100);
        let max = self.max_us as f64 / 1_000.0;
        for (&count, limit) in self.buckets.iter().zip(UPPER_MS) {
            if u128::from(count) >= remaining {
                return Some((limit as f64).min(max));
            }
            remaining -= u128::from(count);
        }
        Some(max)
    }
}

#[derive(Default, Clone)]
struct Totals {
    requests: u64,
    errors: u64,
    bytes_in: u64,
    bytes_out: u64,
    input_tokens: u64,
    output_tokens: u64,
    usage_samples: u64,
    streams: u64,
    active_streams: u64,
    peak_streams: u64,
    completed_streams: u64,
    cancelled_streams: u64,
    failed_streams: u64,
    first_bytes: u64,
    first_byte_nanos: u128,
    first_content: Latency,
    duration: Latency,
}

struct Sample {
    status: u16,
    cancelled: bool,
    stream: bool,
    bytes_in: u64,
    bytes_out: u64,
    duration: Duration,
    first_byte: Option<Duration>,
    first_content: Option<Duration>,
    usage: Option<(u64, u64)>,
}

impl Totals {
    fn open_stream(&mut self) {
        self.active_streams = self.active_streams.saturating_add(1);
        self.peak_streams = self.peak_streams.max(self.active_streams);
    }

    fn record(&mut self, sample: &Sample) {
        self.requests = self.requests.saturating_add(1);
        self.errors = self.errors.saturating_add(u64::from(sample.status >= 400));
        self.bytes_in = self.bytes_in.saturating_add(sample.bytes_in);
        self.bytes_out = self.bytes_out.saturating_add(sample.bytes_out);
        if let Some((input, output)) = sample.usage {
            self.input_tokens = self.input_tokens.saturating_add(input);
            self.output_tokens = self.output_tokens.saturating_add(output);
            self.usage_samples = self.usage_samples.saturating_add(1);
        }
        if sample.stream {
            self.active_streams = self.active_streams.saturating_sub(1);
            self.streams = self.streams.saturating_add(1);
            let end = if sample.cancelled {
                &mut self.cancelled_streams
            } else if (200..300).contains(&sample.status) {
                &mut self.completed_streams
            } else {
                &mut self.failed_streams
            };
            *end = end.saturating_add(1);
        }
        if let Some(elapsed) = sample.first_byte {
            self.first_bytes = self.first_bytes.saturating_add(1);
            self.first_byte_nanos = self.first_byte_nanos.saturating_add(elapsed.as_nanos());
        }
        if let Some(elapsed) = sample.first_content {
            self.first_content.observe(elapsed);
        }
        self.duration.observe(sample.duration);
    }

    fn json(&self) -> Value {
        let first = (self.first_bytes != 0)
            .then(|| self.first_byte_nanos as f64 / self.first_bytes as f64 / 1e6);
        json!({
            "requests":self.requests, "errors":self.errors,
            "bytesIn":self.bytes_in, "bytesOut":self.bytes_out,
            "inputTokens":self.input_tokens,"outputTokens":self.output_tokens,
            "usageSamples":self.usage_samples,
            "usageUnknown": self.requests.saturating_sub(self.usage_samples),
            "usageCoverage": (self.requests != 0).then(|| self.usage_samples as f64 / self.requests as f64),
            "streams":self.streams,
            "activeStreams":self.active_streams,
            "peakStreams":self.peak_streams,
            "completedStreams":self.completed_streams,
            "cancelledStreams":self.cancelled_streams,
            "failedStreams":self.failed_streams,
            "firstByteMs":first,
            "firstContentSamples":self.first_content.samples,
            "firstContentMs":self.first_content.mean_ms(),
            "firstContentP50Ms":self.first_content.percentile_ms(50),
            "firstContentP95Ms":self.first_content.percentile_ms(95),
            "durationP50Ms":self.duration.percentile_ms(50),
            "durationP95Ms":self.duration.percentile_ms(95)
        })
    }
}

/// An AI adapter that already decoded a provider JSON document can supply
/// the numeric usage directly, including for large embedding vectors.
#[derive(Clone, Copy)]
pub struct ReportedUsage(pub u64, pub u64);

#[derive(Default)]
struct Signals {
    usage: OnceLock<ReportedUsage>,
    content: OnceLock<Instant>,
}

/// The decoder already sees each parsed event. Share a timestamp and two
/// numeric totals with accounting, never the model output or tool data.
#[derive(Clone, Default)]
pub struct StreamUsage(Arc<Signals>);
impl StreamUsage {
    pub fn mark_content(&self) {
        self.0.content.get_or_init(Instant::now);
    }

    pub fn finish(&self, usage: ReportedUsage) {
        let _ = self.0.usage.set(usage);
    }
}

pub struct Tracker {
    translated: Option<StreamUsage>,
    reported: Option<ReportedUsage>,
    registry: Arc<Registry>,
    service: String,
    started: Instant,
    first: Option<Duration>,
    stream: bool,
    recorded: bool,
    observer: Option<(usage::Observer, OwnedSemaphorePermit)>,
}

impl Registry {
    fn update(&self, service: &str, update: impl Fn(&mut Totals)) {
        let mut counters = self.counters.lock().unwrap_or_else(|e| e.into_inner());
        update(&mut counters.all);
        let rows = &mut counters.by_service;
        if let Some(row) = rows.get_mut(service) {
            update(row);
        } else {
            let id = if rows.len() < SERVICES {
                service
            } else {
                OTHER
            };
            update(rows.entry(id.into()).or_default());
        }
    }

    pub fn start(self: &Arc<Self>, service: &str, headers: &HeaderMap) -> Tracker {
        self.start_inner(service, headers, true)
    }

    pub fn translated(
        self: &Arc<Self>,
        service: &str,
        response: &axum::response::Response,
    ) -> Tracker {
        let mut tracker = self.start_inner(service, response.headers(), false);
        if let Some(usage) = response.extensions().get::<ReportedUsage>() {
            tracker.reported(*usage);
        }
        tracker.translated = response.extensions().get::<StreamUsage>().cloned();
        tracker
    }

    fn start_inner(self: &Arc<Self>, service: &str, headers: &HeaderMap, observe: bool) -> Tracker {
        let media = headers
            .get(header::CONTENT_TYPE)
            .and_then(|h| h.to_str().ok())
            .and_then(|v| v.split(';').next())
            .unwrap_or_default()
            .trim();
        let stream = media.eq_ignore_ascii_case("text/event-stream");
        let json = media.split_once('/').is_some_and(|(ty, sub)| {
            ty.eq_ignore_ascii_case("application")
                && (sub.eq_ignore_ascii_case("json")
                    || sub
                        .rsplit_once('+')
                        .is_some_and(|(_, suffix)| suffix.eq_ignore_ascii_case("json")))
        });
        let plain = headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .all(|v| v.as_bytes().eq_ignore_ascii_case(b"identity"));
        let observer = if observe && (stream || json) && plain {
            self.slots
                .0
                .clone()
                .try_acquire_owned()
                .ok()
                .map(|slot| (usage::Observer::default(), slot))
        } else {
            None
        };
        if stream {
            self.update(service, Totals::open_stream);
        }
        Tracker {
            translated: None,
            reported: None,
            registry: self.clone(),
            service: service.to_owned(),
            started: Instant::now(),
            first: None,
            stream,
            recorded: false,
            observer,
        }
    }

    pub fn snapshot(&self) -> Option<Value> {
        let counters = self
            .counters
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if counters.by_service.is_empty() {
            return None;
        }
        let mut services = Vec::with_capacity(counters.by_service.len());
        for (id, counts) in counters.by_service {
            let mut row = counts.json();
            row["id"] = id.into();
            services.push(row);
        }
        let mut result = counters.all.json();
        result["services"] = Value::Array(services);
        Some(result)
    }
}

impl Tracker {
    pub fn started_at(mut self, start: Instant) -> Self {
        self.started = start;
        self
    }

    pub fn reported(&mut self, usage: ReportedUsage) {
        self.reported = Some(usage);
        self.observer = None;
    }

    pub fn chunk(&mut self, bytes: &[u8], elapsed: Duration) {
        if bytes.is_empty() {
            return;
        }
        self.first.get_or_insert(elapsed);
        if let Some((parser, _)) = &mut self.observer
            && !parser.feed(bytes, self.stream)
        {
            // Free the slot and scratch memory as soon as observation stops.
            self.observer = None;
        }
    }

    #[cfg(test)]
    pub fn finish(self, status: u16, bytes_in: u64, bytes_out: u64) -> Option<(u64, u64)> {
        self.finish_with_reason(status, bytes_in, bytes_out, "")
    }

    pub fn finish_with_reason(
        mut self,
        status: u16,
        bytes_in: u64,
        bytes_out: u64,
        reason: &str,
    ) -> Option<(u64, u64)> {
        let usage = if (200..300).contains(&status) {
            self.reported
                .or_else(|| self.translated.as_ref()?.0.usage.get().copied())
                .map(|v| (v.0, v.1))
                .or_else(|| self.observer.take()?.0.finish(self.stream))
        } else {
            None
        };
        self.record(status, bytes_in, bytes_out, reason == "cancelled", usage);
        usage
    }

    fn record(
        &mut self,
        status: u16,
        bytes_in: u64,
        bytes_out: u64,
        cancelled: bool,
        usage: Option<(u64, u64)>,
    ) {
        let sample = Sample {
            status,
            cancelled,
            stream: self.stream,
            bytes_in,
            bytes_out,
            duration: self.started.elapsed(),
            first_byte: self.first,
            first_content: self
                .translated
                .as_ref()
                .and_then(|signals| signals.0.content.get())
                .and_then(|t| t.checked_duration_since(self.started)),
            usage,
        };
        self.recorded = true;
        self.registry
            .update(&self.service, |row| row.record(&sample));
    }
}

impl Drop for Tracker {
    fn drop(&mut self) {
        // Access normally supplies the definitive status and byte counts.
        // If a tracker is abandoned, never leave an immortal active stream.
        if self.stream && !self.recorded {
            self.record(499, 0, 0, true, None);
        }
    }
}
