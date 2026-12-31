//! Optional HTTP response accounting for services explicitly marked as LLM.
//! Observation is best-effort. Only numeric totals survive the response.
use http::{HeaderMap, header};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
    time::Duration,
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
    by_service: Mutex<BTreeMap<String, Totals>>,
    slots: Slots,
}

#[derive(Default, Clone, Copy)]
struct Totals {
    requests: u64,
    errors: u64,
    bytes_in: u64,
    bytes_out: u64,
    input_tokens: u64,
    output_tokens: u64,
    usage_samples: u64,
    streams: u64,
    first_bytes: u64,
    first_byte_nanos: u128,
}

impl Totals {
    fn merge(&mut self, other: Self) {
        self.requests = self.requests.saturating_add(other.requests);
        self.errors = self.errors.saturating_add(other.errors);
        self.bytes_in = self.bytes_in.saturating_add(other.bytes_in);
        self.bytes_out = self.bytes_out.saturating_add(other.bytes_out);
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.usage_samples = self.usage_samples.saturating_add(other.usage_samples);
        self.streams = self.streams.saturating_add(other.streams);
        self.first_bytes = self.first_bytes.saturating_add(other.first_bytes);
        self.first_byte_nanos = self.first_byte_nanos.saturating_add(other.first_byte_nanos);
    }

    fn json(&self) -> Value {
        let first = (self.first_bytes != 0)
            .then(|| self.first_byte_nanos as f64 / self.first_bytes as f64 / 1e6);
        json!({
            "requests":self.requests, "errors":self.errors,
            "bytesIn":self.bytes_in, "bytesOut":self.bytes_out,
            "inputTokens":self.input_tokens,"outputTokens":self.output_tokens,
            "usageSamples":self.usage_samples, "streams":self.streams,"firstByteMs":first
        })
    }
}

/// An AI adapter that already decoded a provider JSON document can supply
/// the numeric usage directly, including for large embedding vectors.
#[derive(Clone, Copy)]
pub struct ReportedUsage(pub u64, pub u64);

/// The AI decoder already sees each parsed event. Only the last complete
/// numeric pair crosses into accounting, never the model output or tool data.
#[derive(Clone, Default)]
pub struct StreamUsage(Arc<std::sync::OnceLock<ReportedUsage>>);
impl StreamUsage {
    pub fn finish(&self, usage: ReportedUsage) {
        let _ = self.0.set(usage);
    }
}

pub struct Tracker {
    translated: Option<StreamUsage>,
    reported: Option<ReportedUsage>,
    registry: Arc<Registry>,
    service: String,
    first: Option<Duration>,
    stream: bool,
    observer: Option<(usage::Observer, OwnedSemaphorePermit)>,
}

impl Registry {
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
        Tracker {
            translated: None,
            reported: None,
            registry: self.clone(),
            service: service.to_owned(),
            first: None,
            stream,
            observer,
        }
    }

    pub fn snapshot(&self) -> Option<Value> {
        let rows = self
            .by_service
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if rows.is_empty() {
            return None;
        }
        let mut total = Totals::default();
        let mut services = Vec::with_capacity(rows.len());
        for (id, counts) in rows {
            total.merge(counts);
            let mut row = counts.json();
            row["id"] = id.into();
            services.push(row);
        }
        let mut result = total.json();
        result["services"] = Value::Array(services);
        Some(result)
    }
}

impl Tracker {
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

    pub fn finish(self, status: u16, bytes_in: u64, bytes_out: u64) -> Option<(u64, u64)> {
        let mut counts = Totals {
            requests: 1,
            errors: u64::from(status >= 400),
            bytes_in,
            bytes_out,
            streams: u64::from(self.stream),
            first_bytes: u64::from(self.first.is_some()),
            first_byte_nanos: self.first.unwrap_or_default().as_nanos(),
            ..Default::default()
        };
        if (200..300).contains(&status)
            && let Some((input, output)) = self
                .reported
                .or_else(|| self.translated?.0.get().copied())
                .map(|v| (v.0, v.1))
                .or_else(|| {
                    self.observer
                        .and_then(|(observer, _)| observer.finish(self.stream))
                })
        {
            counts.input_tokens = input;
            counts.output_tokens = output;
            counts.usage_samples = 1;
        }
        let mut rows = self
            .registry
            .by_service
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if let Some(total) = rows.get_mut(&self.service) {
            total.merge(counts);
        } else if rows.len() >= SERVICES {
            rows.entry(OTHER.into()).or_default().merge(counts);
        } else {
            rows.insert(self.service, counts);
        }
        (counts.usage_samples > 0).then_some((counts.input_tokens, counts.output_tokens))
    }
}
