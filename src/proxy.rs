//! Streaming HTTP upstreams. Only unstarted, bodyless read requests are replayable.
mod client;
mod guarded;
mod headers;
mod http1;
#[cfg(test)]
mod network_tests;
#[cfg(test)]
mod tests;

use crate::{
    model::{Endpoint, Service},
    pool::{Flight, Pool},
};
use anyhow::ensure;
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, Method, StatusCode, Version, header::HOST},
    response::{IntoResponse, Response},
};
pub use client::Client;
pub(crate) use guarded::{IdleTimeout, is_idle_timeout};
use hyper::body::Body as _;
use hyper_util::rt::TokioIo;
use std::{net::SocketAddr, time::Duration};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

/// Local gateway failure. A genuine upstream 503 has no such extension.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Failure(pub &'static str);

/// Set only on freshly constructed provider POSTs with a header allowlist.
/// No client-supplied HTTP header can set a Rust request extension.
#[derive(Clone, Copy)]
pub(crate) struct OriginOnly;

/// Return a fresh, bodyless attempt only if there can be no body or trailing data to replay.
fn replay(req: &Request) -> Option<Request> {
    if !matches!(
        req.method(),
        &Method::GET | &Method::HEAD | &Method::OPTIONS
    ) || !req.body().is_end_stream()
        || headers::is_websocket(req.headers())
    {
        return None;
    }
    let mut next = Request::new(Body::empty());
    *next.method_mut() = req.method().clone();
    *next.uri_mut() = req.uri().clone();
    *next.version_mut() = req.version();
    *next.headers_mut() = req.headers().clone();
    if let Some(id) = req.extensions().get::<crate::web::RequestId>() {
        next.extensions_mut().insert(*id);
    }
    Some(next)
}

/// Issue one attempt. The request and response bodies are never collected into memory.
#[allow(clippy::too_many_arguments)]
async fn exchange(
    client: &Client,
    cancel: &CancellationToken,
    service: &Service,
    endpoint: &Endpoint,
    mut req: Request,
    peer: SocketAddr,
    secure: bool,
    flight: &mut Option<Flight>,
) -> anyhow::Result<Response> {
    ensure!(req.method() != Method::CONNECT, "不支持 CONNECT");
    let version = req.version();
    let ws = version == Version::HTTP_11
        && req.method() == Method::GET
        && headers::is_websocket(req.headers());
    let host = match req.headers().get(HOST) {
        Some(value) => {
            value.to_str()?;
            Some(value.clone())
        }
        None => req
            .uri()
            .authority()
            .map(|v| HeaderValue::from_str(v.as_str()))
            .transpose()?,
    };
    let upstream = client
        .upstream(service, endpoint, host.as_ref(), ws)
        .await?;
    if req.method() != Method::POST || req.extensions().get::<OriginOnly>().is_none() {
        headers::prepare(req.headers_mut(), host, peer, secure, ws)?;
        // Apply after hop-by-hop filtering, including Connection nominations.
        if let Some(id) = req.extensions().get::<crate::web::RequestId>().copied() {
            req.headers_mut().insert("x-request-id", id.header());
        }
    }
    let downstream = ws.then(|| hyper::upgrade::on(&mut req));
    *req.version_mut() = if service.protocol == "h2c" {
        Version::HTTP_2
    } else {
        Version::HTTP_11
    };
    req.extensions_mut().clear();
    let mut reply = upstream.request(req).await?;
    let switched = reply.status() == StatusCode::SWITCHING_PROTOCOLS;
    if switched {
        ensure!(
            ws && headers::is_websocket(reply.headers()),
            "上游返回未经请求的协议切换"
        );
        if let Some(downstream) = downstream {
            let upstream = hyper::upgrade::on(&mut reply);
            let cancel = cancel.clone();
            // 101 has no HTTP response body. Transfer the slot before the
            // response can be returned, retaining it throughout the tunnel.
            let slot = flight.take();
            tokio::spawn(async move {
                let _slot = slot;
                let bridge = async move {
                    let (a, b) = tokio::try_join!(downstream, upstream)?;
                    // Unlike raw TCP forwarding, an upgraded WebSocket ends
                    // on transport EOF. Do not wait for a silent peer to close
                    // the other direction after the client has disappeared.
                    let (mut ar, mut aw) = tokio::io::split(TokioIo::new(a));
                    let (mut br, mut bw) = tokio::io::split(TokioIo::new(b));
                    tokio::select! {
                        done = tokio::io::copy(&mut ar, &mut bw) => done?,
                        done = tokio::io::copy(&mut br, &mut aw) => done?,
                    };
                    Ok::<_, anyhow::Error>(())
                };
                tokio::select! {
                    ()=cancel.cancelled()=>(),
                    outcome=bridge=>if outcome.is_err(){ tracing::debug!("WebSocket 会话结束"); }
                }
            });
        }
    }
    headers::strip_hop(reply.headers_mut(), switched);
    *reply.version_mut() = version;
    reply.extensions_mut().clear();
    Ok(reply)
}

fn failure(code: StatusCode, endpoint: String, reason: &'static str) -> (Response, String) {
    let mut response = (code, code.canonical_reason().unwrap_or("Gateway error")).into_response();
    response.extensions_mut().insert(Failure(reason));
    (response, endpoint)
}

pub async fn forward(
    client: &Client,
    pool: &Pool,
    shutdown: &CancellationToken,
    backend: crate::pool::Backend<'_>,
    mut req: Request,
    peer: SocketAddr,
    secure: bool,
) -> (Response, String) {
    let service = backend.service;
    if req.method() == Method::CONNECT {
        return failure(
            StatusCode::METHOD_NOT_ALLOWED,
            String::new(),
            "invalid_request",
        );
    }
    let Ok(mut flight) = pool.admit(service) else {
        crate::web::grpc::on_rejection(&mut req).await;
        return failure(
            StatusCode::SERVICE_UNAVAILABLE,
            String::new(),
            "service_busy",
        );
    };
    let budget = match service.timeout_ms {
        0 => 30_000,
        ms => ms.min(86_400_000),
    };
    let deadline = Instant::now() + Duration::from_millis(budget);
    let mut target = crate::metrics::buffers::label();
    let mut selected = backend.select(pool);
    loop {
        let Some(selection) = selected else {
            crate::web::grpc::on_rejection(&mut req).await;
            return failure(StatusCode::SERVICE_UNAVAILABLE, target, "no_healthy");
        };
        let endpoint = selection.endpoint();
        client::record_target(endpoint, &mut target);
        let next = if selection.can_retry() {
            replay(&req)
        } else {
            None
        };
        let request = exchange(
            client,
            shutdown,
            service,
            endpoint,
            req,
            peer,
            secure,
            &mut flight,
        );
        let result = tokio::select! {
            biased;
            ()=shutdown.cancelled()=>return failure(StatusCode::SERVICE_UNAVAILABLE,target, "shutdown"),
            result=timeout_at(deadline,request)=>result,
        };
        match result {
            Ok(Ok(response)) => {
                selection.report(!response.status().is_server_error());
                let response = match flight {
                    Some(slot) if !response.body().is_end_stream() => {
                        guarded::wrap(response, slot, service.response_idle_ms)
                    }
                    _ => response,
                };
                return (response, target);
            }
            Err(_) => {
                selection.report(false);
                return failure(StatusCode::GATEWAY_TIMEOUT, target, "upstream_timeout");
            }
            Ok(Err(err)) => {
                if err
                    .chain()
                    .any(|e| e.is::<http_body_util::LengthLimitError>())
                {
                    return failure(StatusCode::PAYLOAD_TOO_LARGE, target, "body_limit");
                }
                if err.chain().any(|e| {
                    e.downcast_ref::<hyper::Error>()
                        .is_some_and(hyper::Error::is_user)
                }) {
                    return failure(StatusCode::BAD_REQUEST, target, "invalid_request");
                }
                let Some(retry) = next else {
                    selection.report(false);
                    return failure(StatusCode::BAD_GATEWAY, target, "upstream_error");
                };
                selected = selection.after_failure();
                req = retry;
            }
        }
    }
}
