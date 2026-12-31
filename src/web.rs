//! Connection handling is separate from administration. A request sees one revision.
pub(crate) mod grpc;
use crate::{
    affinity::Key,
    files,
    index::Index,
    metrics::{Active, GrpcStatus, Metrics, Trace, Upload, WsContext},
    model::{AffinitySource, Config, HostHeader, Listener, MAX_REQUEST_AUTHORITY_BYTES, Route},
    policy, proxy, routing,
    runtime::Runtime,
};
use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{
        HeaderValue, StatusCode,
        header::{HOST, LOCATION},
        uri::Authority,
    },
    response::{IntoResponse, Response},
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use hyper::{body::Incoming, service::service_fn};
use hyper_util::{
    rt::{TokioExecutor, TokioIo, TokioTimer},
    server::conn::auto::Builder,
};
use rand::Rng;
use std::{
    convert::Infallible,
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::{Arc, OnceLock},
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

/// The extension is created only on opted-in routes. Client headers cannot
/// supply it. Reuse one UUID for every attempt and for the final response.
#[derive(Clone, Copy)]
pub(crate) struct RequestId(uuid::Uuid);

impl RequestId {
    pub(crate) fn generate() -> Self {
        Self(uuid::Uuid::new_v4())
    }
    pub(crate) fn header(self) -> HeaderValue {
        let mut buf = uuid::Uuid::encode_buffer();
        HeaderValue::from_str(self.0.hyphenated().encode_lower(&mut buf)).expect("ASCII UUID")
    }
}

struct Access {
    active: Active,
    start: Instant,
    trace: Trace,
    method: http::Method,
    route: String,
    service: String,
    llm: Option<Box<crate::llm::Tracker>>,
    ai: Option<Box<crate::ai::stats::Lease>>,
    consumer: Option<Box<policy::ConsumerLease>>,
    plugin: Option<Box<crate::plugins::Receipt>>,
    _node: Option<crate::pool::NodeFlight>,
    incomplete: bool,
    upstream: String,
    status: u16,
    received: Option<Arc<Upload>>,
    sent: u64,
}

impl Drop for Access {
    fn drop(&mut self) {
        let received = self.received.take().map_or(0, |upload| {
            upload.finish(&self.route, &self.service, self.method.as_str())
        });
        if self.incomplete {
            self.status = 499;
            self.trace.reason = "cancelled";
            if self.trace.grpc_status.is_some() {
                self.trace.grpc_status = Some(GrpcStatus::CANCELLED);
            }
        }
        let usage = self.llm.take().and_then(|tracker| {
            tracker.finish_with_reason(self.status, received, self.sent, self.trace.reason)
        });
        if let Some(lease) = self.ai.take() {
            lease.finish_with_reason(self.status, usage, self.trace.reason);
        }
        if let Some(consumer) = self.consumer.take() {
            consumer.finish(usage);
        }
        if let Some(receipt) = self.plugin.take() {
            receipt.finish(self.status, received, self.sent, usage);
        }
        self.active.record_target_at(
            if self.route.is_empty() {
                "<unmatched>"
            } else {
                &self.route
            },
            self.method.as_str(),
            self.status,
            self.start.elapsed(),
            &self.upstream,
            received,
            self.sent,
            &self.service,
            self.trace,
        );
        crate::metrics::buffers::recycle([
            std::mem::take(&mut self.route),
            std::mem::take(&mut self.service),
            std::mem::take(&mut self.upstream),
        ]);
    }
}
// Wrap data frames without decoding or buffering them. gRPC trailers must pass unchanged.
struct Measured {
    body: Body,
    received: Option<Arc<Upload>>,
    access: Option<Access>,
}
impl HttpBody for Measured {
    type Data = Bytes;
    type Error = axum::Error;
    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        // The writer can finish on a trailer without asking for another frame.
        // Incoming may still have an unknown size for chunked responses.
        let ended = match &frame {
            Poll::Pending => false,
            Poll::Ready(None) => true,
            Poll::Ready(Some(Ok(f))) if f.is_trailers() => true,
            Poll::Ready(_) => self.body.is_end_stream(),
        };
        if ended && let Some(log) = &mut self.access {
            log.incomplete = false;
        }
        match &frame {
            Poll::Ready(Some(Ok(f))) => {
                if let Some(bytes) = f.data_ref() {
                    let n = bytes.len() as u64;
                    if let Some(received) = &self.received {
                        received.observe(n);
                    }
                    if let Some(log) = &mut self.access {
                        log.sent += n;
                        // A single, final DATA frame is already accounted for
                        // by Access::drop. Other streams report every frame,
                        // including their final one, in the transfer minute.
                        if log.incomplete || log.trace.streamed_out {
                            log.trace.streamed_out = true;
                            log.active.stream_bytes(0, n);
                        }
                        if !bytes.is_empty()
                            && let Some(tracker) = &mut log.llm
                        {
                            tracker.chunk(bytes, log.start.elapsed());
                        }
                    }
                } else if let Some(trailers) = f.trailers_ref()
                    && let Some(log) = &mut self.access
                    && let Some(code) = &mut log.trace.grpc_status
                {
                    *code = if *code == GrpcStatus::MISSING {
                        grpc::status(trailers, true)
                    } else {
                        GrpcStatus::INVALID
                    };
                }
            }
            Poll::Ready(Some(Err(error))) => {
                if let Some(log) = &mut self.access {
                    log.incomplete = false;
                    (log.status, log.trace.reason) = if proxy::is_idle_timeout(error) {
                        (504, "idle_timeout")
                    } else {
                        (502, "stream_error")
                    };
                }
            }
            _ => {}
        }
        if ended && self.received.is_some() {
            self.received = None;
        }
        frame
    }
}

pub async fn connection(
    rt: Arc<Runtime>,
    listener: Listener,
    socket: crate::lease::Socket,
    peer: SocketAddr,
    stop: CancellationToken,
) {
    if listener.protocol == "https" {
        let Some(acceptor) = rt.snapshot().tls.get(&listener.id) else {
            return;
        };
        let Ok(Ok(tls)) = timeout(Duration::from_secs(10), acceptor.accept(socket)).await else {
            return;
        };
        let sni = tls.get_ref().1.server_name().map(str::to_owned);
        serve(rt, listener, peer, tls, stop, sni).await;
    } else {
        serve(rt, listener, peer, socket, stop, None).await;
    }
}
struct Connection {
    rt: Arc<Runtime>,
    listener: Listener,
    peer: SocketAddr,
    sni: Option<String>,
    host: OnceLock<Authority>,
    shutdown: CancellationToken,
}

async fn serve<T: AsyncRead + AsyncWrite + Unpin + Send + 'static>(
    rt: Arc<Runtime>,
    listener: Listener,
    peer: SocketAddr,
    socket: T,
    stop: CancellationToken,
    sni: Option<String>,
) {
    let mut builder = Builder::new(TokioExecutor::new());
    builder
        .http1()
        .timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(15))
        .max_headers(128);
    builder
        .http2()
        .max_concurrent_streams(128)
        .max_header_list_size(32768);
    // Hyper can keep many requests on one connection. Share its immutable
    // options, including the certificate list, across all streams.
    // Register once per transport with global shutdown. Each request can
    // then wait on the connection-local queue. Listener retirement still
    // drains in-flight requests independently via `stop`.
    let options = Arc::new(Connection {
        shutdown: rt.cancel.child_token(),
        rt,
        listener,
        peer,
        sni,
        host: OnceLock::new(),
    });
    let service = service_fn(move |raw: hyper::Request<Incoming>| {
        let options = options.clone();
        async move {
            let req = raw.map(|body| {
                if body.is_end_stream() {
                    Body::empty()
                } else {
                    Body::new(body)
                }
            });
            Ok::<_, Infallible>(process(&options, req).await)
        }
    });
    let conn = builder.serve_connection_with_upgrades(TokioIo::new(socket), service);
    tokio::pin!(conn);
    tokio::select! {
      _=&mut conn=>{},
      _=stop.cancelled()=>{
       conn.as_mut().graceful_shutdown();
       let _=timeout(Duration::from_secs(10),conn).await;
      }
    }
}
async fn process(conn: &Connection, req: Request) -> Response<Measured> {
    let (req, mut log) = measure_request(&conn.rt.metrics, req);
    let response = dispatch(conn, req, &mut log).await;
    measure_response(log, response)
}

fn measure_request(metrics: &Arc<Metrics>, req: Request) -> (Request, Access) {
    let rpc = grpc::native(&req);
    let mut log = Access {
        active: metrics.enter(),
        start: Instant::now(),
        trace: Trace {
            http: true,
            grpc_status: rpc.then_some(GrpcStatus::MISSING),
            ..Trace::default()
        },
        method: req.method().clone(),
        route: String::new(),
        service: String::new(),
        llm: None,
        ai: None,
        consumer: None,
        plugin: None,
        _node: None,
        incomplete: true,
        upstream: String::new(),
        status: 499,
        received: None,
        sent: 0,
    };
    let req = req.map(|body| {
        if body.is_end_stream() {
            body
        } else {
            log.trace.streamed_in = true;
            log.received = Some(Upload::new(metrics));
            Body::new(Measured {
                body,
                received: log.received.clone(),
                access: None,
            })
        }
    });
    (req, log)
}

fn measure_response(mut log: Access, mut response: Response) -> Response<Measured> {
    if let Some(id) = log.trace.request_id {
        response
            .headers_mut()
            .insert("x-request-id", RequestId(id).header());
    }
    log.status = response.status().as_u16();
    if log.trace.grpc_status.is_some() {
        if log.status >= 500 {
            grpc::failure(&mut response, log.trace.reason);
        }
        log.trace.grpc_status = Some(grpc::status(
            response.headers(),
            response.body().is_end_stream(),
        ));
    }
    response.map(|body| {
        log.incomplete = log.method != http::Method::HEAD
            && !matches!(log.status, 100..=199 | 204 | 304)
            && !body.is_end_stream();
        Measured {
            body,
            access: Some(log),
            received: None,
        }
    })
}
fn authority(req: &Request, cache: &OnceLock<Authority>) -> Option<Authority> {
    let mut hosts = req.headers().get_all(HOST).iter();
    let header = match hosts.next() {
        Some(v) => {
            if hosts.next().is_some() {
                return None;
            }
            if let Some(cached) = cache
                .get()
                .filter(|a| a.as_str().as_bytes() == v.as_bytes())
            {
                Some(cached.clone())
            } else {
                Some(v.to_str().ok()?.parse::<Authority>().ok()?)
            }
        }
        None => None,
    };
    let uri = req.uri().authority();
    if let (Some(h), Some(u)) = (&header, uri)
        && h != u
    {
        return None;
    }
    let a = header.or_else(|| uri.cloned())?;
    if a.as_str().contains('@') || a.host().is_empty() {
        return None;
    }
    // A connection may carry many origins, including concurrent H2 requests.
    // Cache one small validated authority. Every hit still checks both sources.
    if cache.get().is_none() && a.as_str().len() <= MAX_REQUEST_AUTHORITY_BYTES {
        let _ = cache.set(a.clone());
    }
    Some(a)
}
// Choose once, before proxy::forward handles retries within the chosen service.
// A canary can narrow the primary's ACL but never expand it. Attribute denials
// to the service that blocked the request, including on a full cutover.
fn proxy_service<'a>(
    index: &'a Index,
    cfg: &'a Config,
    route: &Route,
    peer: IpAddr,
    logged: &mut String,
    draw: impl FnOnce() -> u8,
) -> Result<(crate::pool::Backend<'a>, Option<Key>), StatusCode> {
    let mut check = |id: &str| {
        let (service, acl) = index.upstream(cfg, id).ok_or(StatusCode::BAD_GATEWAY)?;
        logged.clone_from(&service.service.id);
        acl.allows(peer)
            .then_some(service)
            .ok_or(StatusCode::FORBIDDEN)
    };
    let primary = check(&route.service_id)?;
    // The peer was resolved for this request. Hash it at most once and never
    // before the primary ACL. A 100% cutover alone needs no draw or key.
    let client = route
        .affinity
        .filter(|a| a.source == AffinitySource::ClientIp);
    let key = client
        .filter(|a| a.sticky || matches!(route.canary_percent, 1..=99))
        .map(|_| Key::client_ip(&route.id, peer));
    let backend = match route.canary_percent {
        0 => primary,
        100 => check(&route.canary_service_id)?,
        percent if key.as_ref().map_or_else(draw, Key::bucket) < percent => {
            check(&route.canary_service_id)?
        }
        _ => primary,
    };
    let sticky = client.filter(|a| a.sticky).and(key);
    Ok((backend, sticky))
}

async fn dispatch(conn: &Connection, mut req: Request, log: &mut Access) -> Response {
    let rt = &conn.rt;
    let l = &conn.listener;
    log.trace.reason = "invalid_request";
    let Some(authority) = authority(&req, &conn.host) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let host = authority.host().trim_end_matches('.');
    if conn
        .sni
        .as_deref()
        .is_some_and(|name| !name.trim_end_matches('.').eq_ignore_ascii_case(host))
    {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    let Ok(path) = routing::normalize_path(req.uri().path()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let snap = rt.snapshot();
    log.trace.revision = snap.revision;
    let cfg = &snap.config;
    let Some(route) = snap.index.find(cfg, &l.id, host, &path, &req) else {
        log.trace.reason = "unmatched";
        return StatusCode::NOT_FOUND.into_response();
    };
    log.route = crate::metrics::buffers::label();
    log.route.clone_from(&route.id);
    if route.request_id {
        log.trace.request_id = Some(RequestId::generate().0);
    }
    // Resolve on this request's snapshot, even on a reused HTTP/2 transport.
    let peer = match snap.index.resolve_peer(&l.id, conn.peer, req.headers()) {
        Ok(peer) => peer,
        Err(status) => {
            log.trace.reason = "invalid_source";
            return status.into_response();
        }
    };
    if let Some(plan) = route.aggregate.as_deref() {
        if let Err(status) = crate::aggregate::check(&snap, plan, peer.ip()) {
            log.trace.reason = if status == StatusCode::FORBIDDEN {
                "forbidden"
            } else {
                "internal"
            };
            return status.into_response();
        }
        if crate::aggregate::invalid_request(&req, false) {
            log.trace.reason = "invalid_request";
            return StatusCode::BAD_REQUEST.into_response();
        }
    }
    let (service, mut sticky) = if route.action == "proxy" {
        log.service = crate::metrics::buffers::label();
        let selected = proxy_service(&snap.index, cfg, route, peer.ip(), &mut log.service, || {
            rand::thread_rng().gen_range(0..100)
        });
        if !route.canary_service_id.is_empty() {
            log.trace.canary = Some(log.service == route.canary_service_id);
        }
        match selected {
            Ok((backend, key)) => {
                // Use the selected service's rule before policy side effects,
                // admission or health accounting. Other modes keep their limits.
                if matches!(
                    backend.service.host_header.as_deref(),
                    Some(HostHeader::RequestAuthority {})
                ) && !routing::valid_request_authority(&authority)
                {
                    return StatusCode::BAD_REQUEST.into_response();
                }
                (Some(backend), key)
            }
            Err(status) => {
                log.trace.reason = if status == StatusCode::FORBIDDEN {
                    "forbidden"
                } else {
                    "internal"
                };
                return status.into_response();
            }
        }
    } else {
        (None, None)
    };
    // Ordinary, canonical origin-form URIs can go upstream unchanged.
    // A URI authority must never override the configured destination.
    let rewritten = if !matches!(route.action.as_str(), "proxy" | "static" | "ai")
        || (req.uri().authority().is_none()
            && matches!(path, std::borrow::Cow::Borrowed(_))
            && !route.strip_prefix
            && route.rewrite_prefix.is_empty()
            && route.action != "ai")
    {
        None
    } else {
        let mut rewritten = routing::rewrite(route, &path);
        if let Some(q) = req.uri().query() {
            rewritten.push('?');
            rewritten.push_str(q);
        }
        let Ok(uri) = rewritten.parse::<http::Uri>() else {
            return StatusCode::BAD_REQUEST.into_response();
        };
        Some(uri)
    };
    if let Some(id) = log.trace.request_id {
        req.extensions_mut().insert(RequestId(id));
    }
    log.trace.reason = "internal";
    let Some(chain) = snap.index.policies.chain(cfg, route) else {
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let origin = chain
        .cors()
        .is_some()
        .then(|| policy::origin(req.headers()))
        .flatten();
    let mut response = match rt.policies.apply(chain, route, peer, &mut req) {
        Err(res) => {
            log.trace.reason = match res.status() {
                StatusCode::NO_CONTENT => "preflight",
                StatusCode::PAYLOAD_TOO_LARGE => "body_limit",
                _ => "policy",
            };
            res
        }
        Ok(consumer) => {
            log.consumer = consumer.map(Box::new);
            let plugin = chain.plugin();
            let by_consumer = policy::uses_consumer_affinity(route);
            let identity = if plugin.is_some() || by_consumer {
                policy::consumer_identity(&req, cfg)
            } else {
                None
            };
            if by_consumer {
                // Only the authenticated identity from this snapshot is valid.
                // Do not fall back to an IP, a request header or round robin.
                let Some((policy_id, consumer_id)) = identity else {
                    let mut denied = StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    policy::after(chain, origin.as_ref(), &mut denied);
                    return denied;
                };
                sticky = Some(Key::consumer(&route.id, policy_id, consumer_id));
            }
            if let Some((policy_id, binding)) = plugin {
                // Do not start an authorization without enough time to
                // finish it. An accepted receipt still follows the parent
                // when the shared budget subsequently expires.
                if let Some(plan) = route.aggregate.as_deref()
                    && tokio::time::Instant::now()
                        + Duration::from_millis(binding.effective_timeout_ms())
                        > crate::aggregate::deadline(log.start, plan)
                {
                    log.trace.reason = "aggregate_timeout";
                    let mut timed_out = crate::aggregate::timeout();
                    policy::after(chain, origin.as_ref(), &mut timed_out);
                    return timed_out;
                }
                let context = crate::plugins::Context {
                    request_id: log.trace.request_id.unwrap_or_else(uuid::Uuid::new_v4),
                    revision: snap.revision,
                    policy: policy_id,
                    route: &route.id,
                    method: &log.method,
                    consumer_policy: identity.map(|(source, _)| source),
                    consumer: identity.map(|(_, name)| name),
                };
                // One authorization per logical HTTP exchange. Keep optional
                // I/O state out of the common proxy future and never forward
                // an explicitly consumed bearer to the upstream.
                match Box::pin(rt.plugins.authorize(binding, context, req.headers_mut())).await {
                    Ok(receipt) => log.plugin = receipt,
                    Err(status) => {
                        log.trace.reason = if status.is_server_error() {
                            "plugin_unavailable"
                        } else {
                            "plugin_denied"
                        };
                        let mut denied = status.into_response();
                        policy::after(chain, origin.as_ref(), &mut denied);
                        return denied;
                    }
                }
            }
            if !req.headers().contains_key(HOST)
                && let Ok(h) = HeaderValue::from_str(authority.as_str())
            {
                req.headers_mut().insert(HOST, h);
            }
            if let Some(uri) = rewritten {
                let original = std::mem::replace(req.uri_mut(), uri);
                if route.action == "static" {
                    // A stripped mount point and its slash form both resolve to "/".
                    req.extensions_mut()
                        .insert(axum::extract::OriginalUri(original));
                }
            }
            log.trace.reason = match route.action.as_str() {
                "proxy" => "upstream",
                "ai" => "ai",
                "static" => "static",
                "redirect" => "redirect",
                _ => "internal",
            };
            match route.action.as_str() {
                "proxy" => {
                    let Some(backend) = service else {
                        return StatusCode::BAD_GATEWAY.into_response();
                    };
                    let service = backend.service;
                    let observation = service.llm.then(|| rt.llm.clone());
                    // Hyper installs the upgrade handle only on eligible
                    // connections. Leave it for proxy::exchange to consume
                    // after checking the WebSocket headers. Most requests
                    // have no extensions, avoiding another header lookup.
                    if req
                        .extensions()
                        .get::<hyper::upgrade::OnUpgrade>()
                        .is_some()
                        && req.method() == http::Method::GET
                        && req.version() == http::Version::HTTP_11
                    {
                        req.extensions_mut().insert(WsContext::new(
                            Arc::clone(&rt.metrics),
                            &log.route,
                            &log.service,
                        ));
                    }
                    let (res, target) = proxy::forward_tracked(
                        &rt.client,
                        &rt.pool,
                        &conn.shutdown,
                        backend,
                        req,
                        peer,
                        l.protocol == "https",
                        Some(&mut log._node),
                        sticky,
                    )
                    .await;
                    if let Some(registry) = observation {
                        log.llm = Some(Box::new(
                            registry
                                .start(&service.id, res.headers())
                                .started_at(log.start),
                        ));
                    }
                    log.upstream = target;
                    res
                }
                "ai" => {
                    // Keep adapter state and its large futures off the ordinary proxy path.
                    let observation = rt.llm.clone();
                    let (res, endpoint, service, lease) = Box::pin(crate::ai::forward(
                        rt,
                        &conn.shutdown,
                        &snap,
                        route,
                        req,
                        peer,
                        l.protocol == "https",
                    ))
                    .await;
                    if let Some(lease) = lease {
                        log.ai = Some(Box::new(lease));
                        log.llm = Some(Box::new(
                            observation.translated(&service, &res).started_at(log.start),
                        ));
                    }
                    log.service = service;
                    log.upstream = endpoint;
                    res
                }
                "aggregate" => {
                    let Some(plan) = route.aggregate.as_deref() else {
                        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                    };
                    if req.method() != http::Method::GET {
                        return StatusCode::METHOD_NOT_ALLOWED.into_response();
                    }
                    // Do not retain the downstream request or its headers
                    // while child requests are waiting on unrelated sockets.
                    drop(req);
                    let (reply, reason) = Box::pin(crate::aggregate::run(
                        rt,
                        &snap,
                        &conn.shutdown,
                        plan,
                        crate::aggregate::deadline(log.start, plan),
                    ))
                    .await;
                    log.trace.reason = reason;
                    reply
                }
                "static" => files::serve(&rt.sites, route, req).await,
                "redirect" => match routing::redirect::location(route, req.uri().query()) {
                    Ok(target) => (
                        StatusCode::from_u16(routing::redirect_code(route))
                            .unwrap_or(StatusCode::TEMPORARY_REDIRECT),
                        [(LOCATION, target)],
                    )
                        .into_response(),
                    Err(status) => {
                        log.trace.reason = "invalid_request";
                        status.into_response()
                    }
                },
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    };
    if let Some(failure) = response.extensions().get::<proxy::Failure>() {
        log.trace.reason = failure.0;
    }
    policy::after(chain, origin.as_ref(), &mut response);
    response
}
#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;

    #[tokio::test]
    async fn streaming_upload_and_sse_are_visible_live_and_settle_once_on_cancel() {
        let metrics = Arc::new(Metrics::new());
        let payload = || {
            Body::from_stream(futures_util::stream::iter([
                Ok::<_, Infallible>("one"),
                Ok("more"),
                Ok("unread"),
            ]))
        };
        let req = Request::post("/stream").body(payload()).unwrap();
        let (mut req, mut log) = measure_request(&metrics, req);
        log.route = "feed".into();
        log.service = "events".into();
        req.body_mut().frame().await.unwrap().unwrap();
        let mut response = Response::new(payload());
        response.headers_mut().insert(
            http::header::CONTENT_TYPE,
            HeaderValue::from_static("text/event-stream"),
        );
        let mut body = measure_response(log, response).into_body();
        body.frame().await.unwrap().unwrap();
        body.frame().await.unwrap().unwrap();
        let live = metrics.snapshot();
        assert_eq!(live["bytesIn"], 3);
        assert_eq!(live["bytesOut"], 7);
        assert_eq!(live["requests"], 0);
        assert_eq!(live["active"], 1);
        assert_eq!(live["services"], serde_json::json!([]));
        drop(req);
        drop(body);
        let end = metrics.snapshot();
        assert_eq!(end["active"], 0);
        assert_eq!(end["bytesIn"], 3);
        assert_eq!(end["bytesOut"], 7);
        assert_eq!(end["services"][0]["bytesIn"], 3);
        assert_eq!(end["services"][0]["bytesOut"], 7);
        assert_eq!(end["requests"], 1);
        assert_eq!(end["logs"][0]["status"], 499);
        assert!(end["logs"][0].get("grpcStatus").is_none());
    }

    #[tokio::test]
    async fn single_frame_get_uses_only_the_completion_counter() {
        let metrics = Arc::new(Metrics::new());
        let (_, log) = measure_request(&metrics, Request::new(Body::empty()));
        let mut body = measure_response(log, Response::new(Body::from("short"))).into_body();
        body.frame().await.unwrap().unwrap();
        assert!(body.is_end_stream());
        assert_eq!(metrics.snapshot()["bytesOut"], 0);
        drop(body);
        let view = metrics.snapshot();
        assert_eq!(view["bytesOut"], 5);
        assert_eq!(view["http"]["samples"], 1);
        assert_eq!(view["errors"], 0);
    }

    #[tokio::test]
    async fn late_upload_data_keeps_its_original_attribution_after_response_eof() {
        let metrics = Arc::new(Metrics::new());
        let body = Body::from_stream(futures_util::stream::iter([
            Ok::<_, Infallible>("one"),
            Ok("late"),
        ]));
        let (mut req, mut log) =
            measure_request(&metrics, Request::post("/upload").body(body).unwrap());
        log.route = "original".into();
        log.service = "old".into();
        req.body_mut().frame().await.unwrap().unwrap();
        drop(measure_response(log, Response::new(Body::empty())));
        assert_eq!(metrics.snapshot()["services"][0]["bytesIn"], 3);
        req.body_mut().frame().await.unwrap().unwrap();
        drop(req);
        let view = metrics.snapshot();
        assert_eq!(view["bytesIn"], 7);
        assert_eq!(view["http"]["samples"], 1);
        assert_eq!(view["logs"].as_array().unwrap().len(), 1);
        for key in ["apis", "routes", "services"] {
            assert_eq!(view[key][0]["bytesIn"], 7);
            assert_eq!(view[key][0]["requests"], 1);
        }
    }

    #[test]
    fn proxy_selects_the_requested_share_and_enforces_both_service_acls() {
        let mut cfg = Config::default();
        for (id, denied) in [("main", "192.0.2.1"), ("trial", "192.0.2.2")] {
            cfg.services.push(crate::model::Service {
                id: id.into(),
                deny_ips: vec![denied.into()],
                ..Default::default()
            });
        }
        let index = Index::new(&cfg);
        let mut route = Route {
            service_id: "main".into(),
            canary_service_id: "trial".into(),
            canary_percent: 37,
            ..Default::default()
        };
        let mut logged = String::new();
        let open = "192.0.2.3".parse().unwrap();
        for draw in 0..100 {
            let (chosen, key) =
                proxy_service(&index, &cfg, &route, open, &mut logged, || draw).unwrap();
            assert!(key.is_none());
            let chosen = chosen.service;
            assert_eq!(chosen.id, if draw < 37 { "trial" } else { "main" });
            assert_eq!(logged, chosen.id);
        }
        route.canary_percent = 100;
        for (ip, denied) in [("192.0.2.1", "main"), ("192.0.2.2", "trial")] {
            let peer = ip.parse().unwrap();
            let status = proxy_service(&index, &cfg, &route, peer, &mut logged, || unreachable!());
            assert!(matches!(status, Err(StatusCode::FORBIDDEN)));
            assert_eq!(logged, denied);
        }
        for (percent, expected) in [(100, "trial"), (0, "main")] {
            route.canary_percent = percent;
            let selected =
                proxy_service(&index, &cfg, &route, open, &mut logged, || unreachable!());
            assert_eq!(selected.unwrap().0.service.id, expected);
        }
    }

    #[test]
    fn client_affinity_draws_once_after_the_primary_acl_and_retains_only_sticky_keys() {
        let mut cfg = Config::default();
        for (id, denied) in [("main", "192.0.2.5"), ("trial", "192.0.2.1")] {
            cfg.services.push(crate::model::Service {
                id: id.into(),
                deny_ips: vec![denied.into()],
                ..Default::default()
            });
        }
        let index = Index::new(&cfg);
        let mut route = Route {
            id: "orders".into(),
            service_id: "main".into(),
            canary_service_id: "trial".into(),
            ..Default::default()
        };
        let mut logged = String::new();
        let open = "192.0.2.9".parse().unwrap(); // v1 bucket 11
        for sticky in [false, true] {
            route.affinity = Some(crate::model::Affinity {
                source: AffinitySource::ClientIp,
                sticky,
            });
            for (percent, expected) in [(11, "main"), (12, "trial"), (100, "trial"), (11, "main")] {
                route.canary_percent = percent;
                let (service, key) =
                    proxy_service(&index, &cfg, &route, open, &mut logged, || unreachable!())
                        .unwrap();
                assert_eq!(service.service.id, expected);
                assert_eq!(logged, expected);
                assert_eq!(key.as_ref().map(Key::bucket), sticky.then_some(11));
            }
            route.canary_percent = 80;
            for (ip, denied) in [("192.0.2.5", "main"), ("192.0.2.1", "trial")] {
                let selection = proxy_service(
                    &index,
                    &cfg,
                    &route,
                    ip.parse().unwrap(),
                    &mut logged,
                    || unreachable!(),
                );
                assert!(matches!(selection, Err(StatusCode::FORBIDDEN)));
                assert_eq!(logged, denied);
            }
        }
        route.canary_percent = 0;
        route.canary_service_id.clear();
        let (_, key) =
            proxy_service(&index, &cfg, &route, open, &mut logged, || unreachable!()).unwrap();
        assert_eq!(key.unwrap().bucket(), 11);
        route.affinity.as_mut().unwrap().source = AffinitySource::Consumer;
        let (_, key) =
            proxy_service(&index, &cfg, &route, open, &mut logged, || unreachable!()).unwrap();
        assert!(key.is_none()); // Authentication has not run yet.
    }

    #[test]
    fn cached_host_only_matches_exact_bytes_and_never_hides_conflicts() {
        let cache = OnceLock::new();
        let mut req = Request::builder()
            .header(HOST, "one.test")
            .body(Body::empty())
            .unwrap();
        for name in ["one.test", "one.test", "two.test", "one.test:91"] {
            req.headers_mut().insert(HOST, name.parse().unwrap());
            assert_eq!(authority(&req, &cache).unwrap().as_str(), name);
        }
        req.headers_mut().insert(HOST, "one.test".parse().unwrap());
        *req.uri_mut() = "https://two.test/info".parse().unwrap();
        assert!(authority(&req, &cache).is_none());
        *req.uri_mut() = "/info".parse().unwrap();
        req.headers_mut().append(HOST, "one.test".parse().unwrap());
        assert!(authority(&req, &cache).is_none());
    }

    #[test]
    fn host_and_authority_agree() {
        let absent = Request::builder().uri("/").body(Body::empty()).unwrap();
        assert!(authority(&absent, &OnceLock::new()).is_none());
        let same = Request::builder()
            .uri("http://demo.example.:00080/x")
            .header(HOST, "Demo.Example.:00080")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            authority(&same, &OnceLock::new()).unwrap().as_str(),
            "Demo.Example.:00080"
        );
        let req = Request::builder()
            .uri("https://demo.example/x")
            .header(HOST, "another.example")
            .body(Body::empty())
            .unwrap();
        assert!(authority(&req, &OnceLock::new()).is_none());
        let req = Request::builder()
            .uri("https://demo.example/x")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            authority(&req, &OnceLock::new()).unwrap().host(),
            "demo.example"
        );
    }
}
