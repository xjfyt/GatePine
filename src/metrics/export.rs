use super::{
    Distribution, Metrics, Relaxed, UPPER_US,
    live::{PROTOCOLS, RPC_LABELS, SESSION_UPPER_US},
};
use std::fmt::Write;

mod runtime;

// Configuration IDs already have a strict ASCII grammar. A dotted IPv4
// literal also passes that grammar, but must not become a public label.
fn exportable_id(id: &str) -> bool {
    id.parse::<std::net::IpAddr>().is_err()
}

// Query live resident bytes, not peak RSS (getrusage) or cgroup memory.
#[cfg(target_os = "macos")]
pub(super) fn rss_bytes() -> u64 {
    let mut info = std::mem::MaybeUninit::<libc::proc_taskinfo>::uninit();
    let size = std::mem::size_of::<libc::proc_taskinfo>() as libc::c_int;
    // SAFETY: proc_pidinfo writes at most 'size' bytes to an aligned buffer.
    // We read its integer fields only after a full write for this flavor.
    unsafe {
        let written = libc::proc_pidinfo(
            libc::getpid(),
            libc::PROC_PIDTASKINFO,
            0,
            info.as_mut_ptr().cast(),
            size,
        );
        if written == size {
            info.assume_init().pti_resident_size
        } else {
            0
        }
    }
}

#[cfg(target_os = "linux")]
pub(super) fn rss_bytes() -> u64 {
    let pages = std::fs::read_to_string("/proc/self/statm")
        .ok()
        .and_then(|stat| stat.split_whitespace().nth(1)?.parse::<u64>().ok())
        .unwrap_or(0);
    // SAFETY: sysconf takes a platform-defined scalar constant and no pointers.
    let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    pages.saturating_mul(page_size.max(0) as u64)
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub(super) fn rss_bytes() -> u64 {
    0
}

fn histogram<const N: usize>(
    text: &mut String,
    name: &str,
    sample: &Distribution<N>,
    limits: &[u64],
    protocol: Option<&str>,
) {
    let mut cumulative = 0;
    for (i, value) in sample.buckets.iter().enumerate() {
        cumulative += value;
        let upper = limits
            .get(i)
            .map(|us| (*us as f64 / 1_000_000.0).to_string())
            .unwrap_or_else(|| "+Inf".to_owned());
        write!(text, "{name}_bucket{{").unwrap();
        if let Some(protocol) = protocol {
            write!(text, "protocol=\"{protocol}\",").unwrap();
        }
        writeln!(text, "le=\"{upper}\"}} {cumulative}").unwrap();
    }
    let labels = protocol
        .map(|p| format!("{{protocol=\"{p}\"}}"))
        .unwrap_or_default();
    writeln!(text, "{name}_sum{labels} {}", sample.sum_ns as f64 / 1e9).unwrap();
    writeln!(text, "{name}_count{labels} {cumulative}").unwrap();
}

impl Metrics {
    /// Prometheus text format 0.0.4. Only admitted route identifiers and
    /// fixed protocol and gRPC labels are exposed.
    pub fn prometheus(&self) -> String {
        let data = self.collect(false);
        let mut text = String::with_capacity(16 * 1024);
        for (metric, kind, number) in [
            ("requests_total", "counter", data.total.requests),
            ("errors_total", "counter", data.total.errors),
            ("bytes_in_total", "counter", data.total.bytes_in),
            ("bytes_out_total", "counter", data.total.bytes_out),
            ("active", "gauge", self.active.load(Relaxed)),
            ("uptime_seconds", "gauge", self.started.elapsed().as_secs()),
            ("process_resident_memory_bytes", "gauge", rss_bytes()),
        ] {
            writeln!(
                text,
                "# TYPE gatepine_{metric} {kind}\ngatepine_{metric} {number}"
            )
            .unwrap();
        }
        for (name, sample) in [
            ("gatepine_request_duration_seconds", data.latency.all()),
            ("gatepine_http_request_duration_seconds", data.latency.http),
        ] {
            writeln!(text, "# TYPE {name} histogram").unwrap();
            histogram(&mut text, name, &sample, &UPPER_US, None);
        }
        let name = "gatepine_session_duration_seconds";
        writeln!(text, "# TYPE {name} histogram").unwrap();
        for (protocol, sample) in PROTOCOLS.iter().zip(&data.live.sessions) {
            histogram(&mut text, name, sample, &SESSION_UPPER_US, Some(protocol));
        }
        writeln!(text, "# TYPE gatepine_sessions_active gauge").unwrap();
        for (protocol, active) in PROTOCOLS.iter().zip(&self.active_sessions) {
            writeln!(
                text,
                "gatepine_sessions_active{{protocol=\"{protocol}\"}} {}",
                active.load(Relaxed)
            )
            .unwrap();
        }
        writeln!(text, "# TYPE gatepine_grpc_requests_total counter").unwrap();
        for (status, value) in RPC_LABELS.iter().zip(data.live.rpc) {
            writeln!(
                text,
                "gatepine_grpc_requests_total{{status=\"{status}\"}} {value}"
            )
            .unwrap();
        }

        let mut routes = data.routes.entries;
        let count = routes.len();
        routes.retain(|(id, _)| exportable_id(id));
        writeln!(
            text,
            "# TYPE gatepine_routes_omitted gauge\ngatepine_routes_omitted {}",
            count - routes.len()
        )
        .unwrap();
        routes.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        for (index, metric) in [
            "requests_total",
            "errors_total",
            "bytes_in_total",
            "bytes_out_total",
        ]
        .into_iter()
        .enumerate()
        {
            writeln!(text, "# TYPE gatepine_route_{metric} counter").unwrap();
            for (id, stats) in &routes {
                let count = [
                    stats.requests,
                    stats.errors,
                    stats.bytes_in,
                    stats.bytes_out,
                ][index];
                writeln!(text, "gatepine_route_{metric}{{route=\"{id}\"}} {count}").unwrap();
            }
        }
        text
    }
}
