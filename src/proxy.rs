//! Streaming HTTP upstreams. Only unstarted, bodyless read requests are replayable.
mod client;
mod headers;
mod http1;
#[cfg(test)]
mod network_tests;
#[cfg(test)]
mod tests;

use crate::{
    model::{Endpoint, Service},
    pool::Pool,
};
use anyhow::ensure;
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderValue, Method, StatusCode, Version, header::HOST},
    response::{IntoResponse, Response},
};
pub use client::Client;
use hyper::body::Body as _;
use hyper_util::rt::TokioIo;
use std::{net::SocketAddr, time::Duration};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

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
    Some(next)
}

/// Issue one attempt. The request and response bodies are never collected into memory.
async fn exchange(
    client: &Client,
    cancel: &CancellationToken,
    service: &Service,
    endpoint: &Endpoint,
    mut req: Request,
    peer: SocketAddr,
    secure: bool,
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
    let upstream = client.upstream(service, endpoint, host.as_ref(), ws)?;
    if req.method() != Method::POST || req.extensions().get::<OriginOnly>().is_none() {
        headers::prepare(req.headers_mut(), host, peer, secure, ws)?;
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
            tokio::spawn(async move {
                let bridge = async move {
                    let (a, b) = tokio::try_join!(downstream, upstream)?;
                    let (mut a, mut b) = (TokioIo::new(a), TokioIo::new(b));
                    tokio::io::copy_bidirectional(&mut a, &mut b).await?;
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

fn failure(code: StatusCode, endpoint: String) -> (Response, String) {
    (
        (code, code.canonical_reason().unwrap_or("Gateway error")).into_response(),
        endpoint,
    )
}

pub async fn forward(
    client: &Client,
    pool: &Pool,
    shutdown: &CancellationToken,
    service: &Service,
    mut req: Request,
    peer: SocketAddr,
    secure: bool,
) -> (Response, String) {
    if req.method() == Method::CONNECT {
        return failure(StatusCode::METHOD_NOT_ALLOWED, String::new());
    }
    let budget = match service.timeout_ms {
        0 => 30_000,
        ms => ms.min(86_400_000),
    };
    let deadline = Instant::now() + Duration::from_millis(budget);
    let mut retries = service.retries.min(5);
    let mut target = String::new();
    loop {
        let Some(selection) = pool.select(service) else {
            return failure(StatusCode::SERVICE_UNAVAILABLE, target);
        };
        let endpoint = selection.endpoint();
        target = client::address(&endpoint.host, endpoint.port);
        let next = if retries > 0 { replay(&req) } else { None };
        let request = exchange(client, shutdown, service, endpoint, req, peer, secure);
        let result = tokio::select! {
            biased;
            ()=shutdown.cancelled()=>return failure(StatusCode::SERVICE_UNAVAILABLE,target),
            result=timeout_at(deadline,request)=>result,
        };
        match result {
            Ok(Ok(response)) => {
                selection.report(!response.status().is_server_error());
                return (response, target);
            }
            Err(_) => {
                selection.report(false);
                return failure(StatusCode::GATEWAY_TIMEOUT, target);
            }
            Ok(Err(err)) => {
                if err
                    .chain()
                    .any(|e| e.is::<http_body_util::LengthLimitError>())
                {
                    return failure(StatusCode::PAYLOAD_TOO_LARGE, target);
                }
                if err.chain().any(|e| {
                    e.downcast_ref::<hyper::Error>()
                        .is_some_and(hyper::Error::is_user)
                }) {
                    return failure(StatusCode::BAD_REQUEST, target);
                }
                selection.report(false);
                let Some(retry) = next else {
                    return failure(StatusCode::BAD_GATEWAY, target);
                };
                retries -= 1;
                req = retry;
            }
        }
    }
}
