//! Fresh, fixed-path requests. Only validated JSON bytes can cross the
//! boundary into an aggregate. Upstream response headers never cross it.
use super::{Issue, payload};
use crate::{
    model::AggregateSource,
    proxy,
    runtime::{Runtime, Snapshot},
};
use axum::{
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use http_body_util::BodyExt;
use tokio_util::sync::CancellationToken;

pub(super) type Part = Result<Vec<u8>, Issue>;

pub(super) async fn fetch(
    rt: &Runtime,
    snapshot: &Snapshot,
    shutdown: &CancellationToken,
    source: &AggregateSource,
) -> Part {
    let (backend, _) = snapshot
        .index
        .upstream(&snapshot.config, &source.service_id)
        .ok_or(Issue::Unavailable)?;
    let response = proxy::read_json(&rt.client, &rt.pool, shutdown, backend, &source.path)
        .await
        .ok_or(Issue::Unavailable)?;
    collect(response).await
}

fn content_type(headers: &HeaderMap) -> bool {
    let mut types = headers.get_all(header::CONTENT_TYPE).iter();
    let Some(value) = types.next().and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let mut fields = value.split(';');
    if types.next().is_some()
        || !fields
            .next()
            .is_some_and(|s| s.trim().eq_ignore_ascii_case("application/json"))
    {
        return false;
    }
    match fields.next() {
        None => true,
        Some(field) => {
            fields.next().is_none()
                && field.split_once('=').is_some_and(|(key, value)| {
                    let value = value.trim();
                    key.trim().eq_ignore_ascii_case("charset")
                        && (value.eq_ignore_ascii_case("utf-8")
                            || value.eq_ignore_ascii_case("\"utf-8\""))
                })
        }
    }
}

async fn collect(response: Response) -> Part {
    if let Some(proxy::Failure(reason)) = response.extensions().get::<proxy::Failure>() {
        return Err(match *reason {
            "service_busy" => Issue::Busy,
            "no_healthy" | "shutdown" => Issue::Unavailable,
            "upstream_timeout" => Issue::Timeout,
            _ => Issue::Upstream,
        });
    }
    let headers = response.headers();
    if response.status() != StatusCode::OK
        || !content_type(headers)
        || headers.contains_key(header::TRAILER)
        || headers.contains_key(header::CONTENT_ENCODING)
    {
        return Err(Issue::Upstream);
    }
    let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
    let size = if let Some(value) = lengths.next() {
        if lengths.next().is_some() {
            return Err(Issue::Upstream);
        }
        let n = value
            .to_str()
            .ok()
            .and_then(|s| s.parse::<u64>().ok())
            .ok_or(Issue::Upstream)?;
        if n > payload::MAX_BYTES as u64 {
            return Err(Issue::TooLarge);
        }
        Some(n as usize)
    } else {
        None
    };

    let mut bytes = Vec::with_capacity(size.unwrap_or(0));
    let mut body = response.into_body();
    while let Some(frame) = body.frame().await {
        let frame = frame.map_err(|e| {
            if proxy::is_idle_timeout(&e) {
                Issue::Timeout
            } else {
                Issue::Upstream
            }
        })?;
        let chunk = frame.into_data().map_err(|_| Issue::Upstream)?;
        if chunk.len() > payload::MAX_BYTES - bytes.len() {
            return Err(Issue::TooLarge);
        }
        // A non-power-of-two first frame can otherwise cause Vec to double
        // past the source cap when reading a chunked response.
        if bytes.len() + chunk.len() > bytes.capacity() {
            let needed = (bytes.len() + chunk.len()).next_power_of_two();
            bytes.reserve_exact(needed - bytes.len());
        }
        bytes.extend_from_slice(&chunk);
    }
    if size.is_some_and(|expected| expected != bytes.len()) {
        return Err(Issue::Upstream);
    }
    if !payload::valid(&bytes) {
        return Err(Issue::InvalidJson);
    }
    Ok(bytes)
}
