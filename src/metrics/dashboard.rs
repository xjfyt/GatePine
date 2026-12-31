//! Fixed-cardinality counters on the request path. The process sampler runs
//! on dashboard reads only, independently from data-plane latency tracking.
use super::{Histogram, MINUTE_US, MINUTES, Minute, UPPER_US};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Default)]
pub(super) struct Breakdown {
    codes: [u64; 5],
    protocols: [u64; 4],
}

impl Breakdown {
    pub fn record(&mut self, status: u16, method: &str) {
        let code = match status {
            200..=299 => 0,
            300..=399 => 1,
            400..=499 => 2,
            500..=599 => 3,
            _ => 4,
        };
        let protocol = match method {
            "TCP" => 1,
            "UDP" => 2,
            "TLS" => 3,
            _ => 0,
        };
        self.codes[code] += 1;
        self.protocols[protocol] += 1;
    }

    pub fn merge(&mut self, other: Self) {
        for (count, delta) in self.codes.iter_mut().zip(other.codes) {
            *count += delta;
        }
        for (count, delta) in self.protocols.iter_mut().zip(other.protocols) {
            *count += delta;
        }
    }

    pub fn write(&self, result: &mut Value) {
        let [success, redirect, client_error, server_error, other] = self.codes;
        result["statusCodes"] = json!({
            "success": success, "redirect": redirect, "clientError": client_error,
            "serverError": server_error, "other": other
        });
        result["protocols"] = Value::Array(
            ["HTTP", "TCP", "UDP", "TLS"]
                .into_iter()
                .zip(self.protocols)
                .map(|(name, requests)| json!({"name": name, "requests": requests}))
                .collect(),
        );
    }
}

impl Histogram {
    pub(super) fn write(&self, result: &mut Value, count: u64) {
        for (key, rank) in [("p50Ms", 50), ("p90Ms", 90), ("p95Ms", 95), ("p99Ms", 99)] {
            result[key] = self.percentile_ms(rank).into();
        }
        let mean_ms = self.sum_ns as f64 / count.max(1) as f64 / 1e6;
        result["avgMs"] = mean_ms.into();
        result["latencyBuckets"] = Value::Array(
            self.buckets
                .iter()
                .enumerate()
                .map(|(i, count)| {
                    let limit = UPPER_US.get(i).map(|us| *us as f64 / 1000.0);
                    json!({"leMs": limit, "count": count})
                })
                .collect(),
        );
    }
}

// A partial first UTC minute should never be divided by the full 60 seconds.
// Until the first complete period use elapsed monotonic time from process start.
pub(super) fn rate(
    slots: &[Minute; MINUTES],
    requests: u64,
    elapsed: Duration,
    now_us: u64,
) -> f64 {
    if elapsed < Duration::from_micros(MINUTE_US + now_us % MINUTE_US) {
        return if elapsed.is_zero() {
            0.0
        } else {
            requests as f64 / elapsed.as_secs_f64()
        };
    }
    let epoch = (now_us / MINUTE_US).saturating_sub(1);
    let sample = &slots[epoch as usize % MINUTES];
    if sample.epoch == epoch {
        sample.traffic.requests as f64 / 60.0
    } else {
        0.0
    }
}

#[derive(Default)]
pub(super) struct Cpu {
    baseline: Option<(Instant, Duration)>,
    last: Option<f64>,
}

impl Cpu {
    pub fn read(&mut self) -> Option<f64> {
        let used = process_time()?;
        self.update(Instant::now(), used)
    }

    pub(super) fn update(&mut self, now: Instant, used: Duration) -> Option<f64> {
        if let Some((start, previous)) = self.baseline {
            let elapsed = now.saturating_duration_since(start);
            if elapsed < Duration::from_millis(100) {
                return self.last;
            }
            self.last = used
                .checked_sub(previous)
                .map(|delta| delta.as_secs_f64() / elapsed.as_secs_f64() * 100.0);
        }
        self.baseline = Some((now, used));
        self.last
    }
}

#[cfg(unix)]
fn process_time() -> Option<Duration> {
    let mut info = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage receives an aligned writable rusage object. Only use
    // the documented CPU time fields on a successful return.
    let usage = unsafe {
        if libc::getrusage(libc::RUSAGE_SELF, info.as_mut_ptr()) != 0 {
            return None;
        }
        info.assume_init()
    };
    let duration = |t: libc::timeval| {
        Duration::from_secs(t.tv_sec as u64) + Duration::from_micros(t.tv_usec as u64)
    };
    Some(duration(usage.ru_utime) + duration(usage.ru_stime))
}

#[cfg(not(unix))]
fn process_time() -> Option<Duration> {
    None
}
