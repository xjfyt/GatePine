//! Streaming HTTP upstreams. Only unstarted, bodyless read requests are replayable.
mod client;
mod guarded;
mod headers;
mod http1;
#[cfg(test)]
mod network_tests;
#[cfg(test)]
mod tests;
mod websocket;

use crate::{
    metrics::WsContext,
    model::{Endpoint, Service},
    pool::{AttemptBudget, NodeFlight, Pool},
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
use std::net::SocketAddr;
#[cfg(test)]
use std::time::Duration;
use tokio::time::timeout_at;
use tokio_util::sync::CancellationToken;

/// Local gateway failure. A genuine upstream 503 has no such extension.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Failure(pub &'static str);

/// Set only on freshly constructed provider POSTs with a header allowlist.
/// No client-supplied HTTP header can set a Rust request extension.
#[derive(Clone, Copy)]
pub(crate) struct OriginOnly;

// Only read_json can create the internal request that receives unfiltered
// headers. Its caller gets no opportunity to add downstream headers.
#[derive(Clone, Copy)]
struct JsonRead;

pub(crate) async fn read_json(
    client: &Client,
    pool: &Pool,
    shutdown: &CancellationToken,
    backend: crate::pool::Backend<'_>,
    path: &str,
) -> Option<Response> {
    let service = backend.service;
    if !service
        .aggregate_paths
        .iter()
        .any(|allowed| allowed == path)
        || service.preserve_host
        || service.host_header.is_some()
        || service.retries != 0
    {
        return None;
    }
    let request = http::Request::get(path)
        .header(http::header::ACCEPT, "application/json")
        .header(http::header::ACCEPT_ENCODING, "identity")
        .extension(JsonRead)
        .body(Body::empty())
        .ok()?;
    // No client address is forwarded. The typed marker above selects the
    // internal GET, and the service decides the authority and TLS name.
    let (response, _) = forward(
        client,
        pool,
        shutdown,
        backend,
        request,
        SocketAddr::from(([0; 4], 0)),
        false,
    )
    .await;
    Some(response)
}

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
    flight: &mut Option<guarded::Slots>,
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
    let provider = req.method() == Method::POST && req.extensions().get::<OriginOnly>().is_some();
    ensure!(
        !provider || (service.host_header.is_none() && !service.preserve_host),
        "AI 目标不能覆盖回源主机"
    );
    let upstream = client
        .upstream(service, endpoint, host.as_ref(), ws)
        .await?;
    let internal_get = host.is_none() && req.extensions().get::<JsonRead>().is_some();
    if !internal_get && !provider {
        headers::prepare(req.headers_mut(), host, peer, secure, ws)?;
        // Apply after hop-by-hop filtering, including Connection nominations.
        if let Some(id) = req.extensions().get::<crate::web::RequestId>().copied() {
            req.headers_mut().insert("x-request-id", id.header());
        }
    }
    let downstream = ws.then(|| {
        let context = req.extensions_mut().remove::<WsContext>();
        (hyper::upgrade::on(&mut req), context)
    });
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
        if let Some((downstream, context)) = downstream {
            let upstream = hyper::upgrade::on(&mut reply);
            let cancel = cancel.clone();
            // 101 has no HTTP response body. Transfer the slot before the
            // response can be returned, retaining it throughout the tunnel.
            let slot = flight.take();
            tokio::spawn(async move {
                let _slot = slot;
                let bridge = async move {
                    let (a, b) = tokio::try_join!(downstream, upstream)?;
                    websocket::relay(TokioIo::new(a), TokioIo::new(b), context).await?;
                    Ok::<_, anyhow::Error>(())
                };
                tokio::select! {
                    ()=cancel.cancelled()=>(),
                    outcome=bridge=>if outcome.is_err(){ tracing::debug!("WebSocket 会话结束"); }
                }
            });
        }
    }
    if !internal_get {
        headers::strip_hop(reply.headers_mut(), switched);
    }
    // The aggregate validator must still see Trailer, Content-Encoding
    // and the original metadata. It constructs an unrelated parent reply.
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
    req: Request,
    peer: SocketAddr,
    secure: bool,
) -> (Response, String) {
    forward_tracked(
        client, pool, shutdown, backend, req, peer, secure, None, None,
    )
    .await
}

/// The normal HTTP path can store node ownership in its existing access
/// guard. Protocol converters instead keep it on the provider response body.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn forward_tracked(
    client: &Client,
    pool: &Pool,
    shutdown: &CancellationToken,
    backend: crate::pool::Backend<'_>,
    mut req: Request,
    peer: SocketAddr,
    secure: bool,
    active: Option<&mut Option<NodeFlight>>,
    key: Option<crate::affinity::Key>,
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
    let mut budget = AttemptBudget::new(service);
    let mut target = crate::metrics::buffers::label();
    let mut selected = backend.select_with(pool, key);
    loop {
        let Some((selection, node)) = selected.and_then(crate::pool::Selection::start) else {
            crate::web::grpc::on_rejection(&mut req).await;
            return failure(StatusCode::SERVICE_UNAVAILABLE, target, "no_healthy");
        };
        let mut slots = Some(guarded::Slots {
            service: flight,
            node: Some(node),
        });
        let endpoint = selection.endpoint();
        client::record_target(endpoint, &mut target);
        let next = if selection.can_retry() {
            replay(&req)
        } else {
            None
        };
        let request = exchange(
            client, shutdown, service, endpoint, req, peer, secure, &mut slots,
        );
        let result = tokio::select! {
            biased;
            ()=shutdown.cancelled()=>return failure(StatusCode::SERVICE_UNAVAILABLE,target, "shutdown"),
            result=timeout_at(budget.deadline(),request)=>result,
        };
        let (status, reason) = match result {
            Ok(Ok(mut response)) => {
                selection.report(!response.status().is_server_error());
                if let Some(mut slots) = slots
                    && !response.body().is_end_stream()
                {
                    if let Some(active) = active {
                        *active = slots.node.take();
                    }
                    if slots.service.is_some() || slots.node.is_some() {
                        response = guarded::wrap(response, slots, service.response_idle_ms);
                    }
                }
                return (response, target);
            }
            Err(_) => (StatusCode::GATEWAY_TIMEOUT, "upstream_timeout"),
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
                (StatusCode::BAD_GATEWAY, "upstream_error")
            }
        };
        let Some(retry) = next else {
            selection.report(false);
            return failure(status, target, reason);
        };
        if !budget.advance() {
            selection.report(false);
            return failure(StatusCode::GATEWAY_TIMEOUT, target, "upstream_timeout");
        }
        // Keep the service admission but release this particular node before
        // selecting a different one. A timeout never converts into a replay
        // for an unsafe method, or once response headers have arrived.
        flight = slots.and_then(|slots| slots.service);
        selected = selection.after_failure();
        if selected.is_none() && status == StatusCode::GATEWAY_TIMEOUT {
            return failure(status, target, reason);
        }
        req = retry;
    }
}
