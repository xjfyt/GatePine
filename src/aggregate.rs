//! A route-local, bounded fan-out. Source names, paths, identities and
//! credentials are never selected by a downstream query or request body.
mod payload;
mod source;
mod stats;
#[cfg(test)]
mod tests;

use crate::{
    model::Aggregate,
    runtime::{Runtime, Snapshot},
};
use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use futures_util::{StreamExt, stream::FuturesUnordered};
use http_body::Body as _;
use source::Part;
pub(crate) use stats::Registry;
use stats::{Attempt, Outcome};
use std::{net::IpAddr, time::Duration};
use tokio::{sync::OwnedSemaphorePermit, time::Instant};
use tokio_util::sync::CancellationToken;

const MAX_OUTPUT: usize = 258 * 1024;
const ASSEMBLY: Duration = Duration::from_millis(5);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Issue {
    Timeout,
    Busy,
    Unavailable,
    Upstream,
    InvalidJson,
    TooLarge,
}

impl Issue {
    fn label(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Busy => "busy",
            Self::Unavailable => "unavailable",
            Self::Upstream => "upstream",
            Self::InvalidJson => "invalid_json",
            Self::TooLarge => "too_large",
        }
    }
    fn status(self) -> StatusCode {
        match self {
            Self::Timeout => StatusCode::GATEWAY_TIMEOUT,
            Self::Busy | Self::Unavailable => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::BAD_GATEWAY,
        }
    }
}

pub(crate) fn invalid_request(req: &Request, has_query: bool) -> bool {
    if req.method() != Method::GET {
        return false;
    }
    let mut lengths = req.headers().get_all(header::CONTENT_LENGTH).iter();
    has_query
        || req.uri().query().is_some()
        || !req.body().is_end_stream()
        || lengths.next().is_some_and(|value| value != "0")
        || lengths.next().is_some()
        || req.headers().keys().any(|name| {
            matches!(
                name.as_str(),
                "range" | "upgrade" | "trailer" | "transfer-encoding"
            ) || name.as_str().starts_with("if-")
        })
}

// Optional data is optional only *after* permission checks. Fail closed
// before running any plugin or opening a single upstream connection.
pub(crate) fn check(snapshot: &Snapshot, plan: &Aggregate, peer: IpAddr) -> Result<(), StatusCode> {
    for source in &plan.sources {
        let (_, acl) = snapshot
            .index
            .upstream(&snapshot.config, &source.service_id)
            .ok_or(StatusCode::BAD_GATEWAY)?;
        if !acl.allows(peer) {
            return Err(StatusCode::FORBIDDEN);
        }
    }
    Ok(())
}

pub(crate) fn deadline(start: std::time::Instant, plan: &Aggregate) -> Instant {
    Instant::from_std(start) + Duration::from_millis(plan.timeout_ms)
}

async fn collect(
    rt: &Runtime,
    snapshot: &Snapshot,
    shutdown: &CancellationToken,
    plan: &Aggregate,
    attempt: &Attempt<'_>,
    until: Instant,
) -> Vec<Part> {
    let mut pending = FuturesUnordered::new();
    let mut parts = Vec::with_capacity(plan.sources.len());
    for (i, source) in plan.sources.iter().enumerate() {
        parts.push(Err(Issue::Timeout));
        pending.push(async move { (i, source::fetch(rt, snapshot, shutdown, source).await) });
    }
    let mut remaining = parts.len();
    while remaining > 0 && Instant::now() < until {
        let Ok(Some((index, part))) = tokio::time::timeout_at(until, pending.next()).await else {
            break;
        };
        // Synchronous decoding may have crossed the cut-off in one poll.
        if Instant::now() >= until {
            break;
        }
        attempt.source(part.as_ref().err().copied());
        parts[index] = part;
        remaining -= 1;
    }
    // On a cancelled parent this loop is not reached. A timed-out parent
    // drops all uncompleted child exchanges here, including their bodies.
    for _ in 0..remaining {
        attempt.source(Some(Issue::Timeout));
    }
    parts
}

struct Leased {
    bytes: Vec<u8>,
    _slot: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for Leased {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

fn json(status: StatusCode, body: impl Into<Body>) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        body.into(),
    )
        .into_response()
}

fn failure(error: Issue) -> Response {
    json(
        error.status(),
        format!(
            r#"{{"complete":false,"data":{{}},"errors":{{"_gateway":"{}"}}}}"#,
            error.label()
        ),
    )
}

pub(crate) fn timeout() -> Response {
    failure(Issue::Timeout)
}

// The data bytes have already passed the bounded validator. Use them
// verbatim: parsing into a Value and serializing again could round numbers.
fn render(plan: &Aggregate, parts: &[Part]) -> Option<(StatusCode, bool, Vec<u8>)> {
    if parts.len() != plan.sources.len() || !(2..=4).contains(&parts.len()) {
        return None;
    }
    let complete = parts.iter().all(Result::is_ok);
    let status = plan
        .sources
        .iter()
        .zip(parts)
        .filter(|(s, _)| s.required)
        .filter_map(|(_, p)| p.as_ref().err().map(|e| e.status()))
        .max()
        .unwrap_or(StatusCode::OK);
    let size: usize = parts
        .iter()
        .filter_map(|p| p.as_ref().ok().map(Vec::len))
        .sum();
    let capacity = if status.is_success() { size } else { 0 };
    let mut out = Vec::with_capacity((capacity + 512).min(MAX_OUTPUT));
    out.extend_from_slice(if complete {
        br#"{"complete":true,"data":{"#
    } else {
        br#"{"complete":false,"data":{"#
    });
    let mut first = true;
    if status.is_success() {
        for (spec, part) in plan.sources.iter().zip(parts) {
            if let Ok(bytes) = part {
                if !first {
                    out.push(b',');
                }
                first = false;
                serde_json::to_writer(&mut out, &spec.name).ok()?;
                out.push(b':');
                if out.len().checked_add(bytes.len())? > MAX_OUTPUT {
                    return None;
                }
                out.extend_from_slice(bytes);
            }
        }
    }
    out.extend_from_slice(br#"},"errors":{"#);
    first = true;
    for (spec, part) in plan.sources.iter().zip(parts) {
        if let Err(issue) = part {
            if !first {
                out.push(b',');
            }
            first = false;
            serde_json::to_writer(&mut out, &spec.name).ok()?;
            out.push(b':');
            serde_json::to_writer(&mut out, issue.label()).ok()?;
        }
    }
    out.extend_from_slice(b"}}");
    (out.len() <= MAX_OUTPUT).then_some((status, complete, out))
}

pub(crate) async fn run(
    rt: &Runtime,
    snapshot: &Snapshot,
    shutdown: &CancellationToken,
    plan: &Aggregate,
    until: Instant,
) -> (Response, &'static str) {
    let Some((attempt, slot)) = rt.aggregate.start() else {
        return (failure(Issue::Busy), "aggregate_busy");
    };
    let parts = tokio::select! {
        biased;
        () = shutdown.cancelled() => {
            return (failure(Issue::Unavailable), "shutdown");
        }
        parts = collect(rt, snapshot, shutdown, plan, &attempt, until-ASSEMBLY) => parts,
    };
    let result = render(plan, &parts);
    drop(parts);
    if Instant::now() >= until {
        attempt.finish(Outcome::Failed);
        return (timeout(), "aggregate_timeout");
    }
    let Some((status, complete, bytes)) = result else {
        attempt.finish(Outcome::Failed);
        return (failure(Issue::Upstream), "aggregate_failed");
    };
    let (outcome, reason) = match (status, complete) {
        (StatusCode::OK, true) => (Outcome::Complete, "aggregate"),
        (StatusCode::OK, false) => (Outcome::Partial, "aggregate_partial"),
        (StatusCode::GATEWAY_TIMEOUT, _) => (Outcome::Failed, "aggregate_timeout"),
        _ => (Outcome::Failed, "aggregate_failed"),
    };
    let body = Bytes::from_owner(Leased { bytes, _slot: slot });
    attempt.finish(outcome);
    (json(status, body), reason)
}
