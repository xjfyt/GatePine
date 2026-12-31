//! Connection handling is separate from administration. A request sees one revision.
use crate::{
    files,
    metrics::{Active, Metrics},
    model::Listener,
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
use std::{
    convert::Infallible,
    net::SocketAddr,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    task::{Context, Poll},
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncRead, AsyncWrite},
    time::timeout,
};
use tokio_util::sync::CancellationToken;

struct Access {
    metrics: Arc<Metrics>,
    _active: Active,
    start: Instant,
    method: String,
    route: String,
    service: String,
    llm: Option<Box<crate::llm::Tracker>>,
    upstream: String,
    status: u16,
    received: Arc<AtomicU64>,
    sent: u64,
}
impl Drop for Access {
    fn drop(&mut self) {
        let received = self.received.load(Ordering::Relaxed);
        if let Some(tracker) = self.llm.take() {
            tracker.finish(self.status, received, self.sent);
        }
        self.metrics.record_target(
            &self.route,
            &self.method,
            self.status,
            self.start.elapsed(),
            &self.upstream,
            received,
            self.sent,
            &self.service,
        );
    }
}
// Wrap data frames without decoding or buffering them. gRPC trailers must pass unchanged.
struct Measured {
    body: Body,
    received: Option<Arc<AtomicU64>>,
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
        match &frame {
            Poll::Ready(Some(Ok(f))) => {
                if let Some(bytes) = f.data_ref() {
                    if let Some(count) = &self.received {
                        count.fetch_add(bytes.len() as u64, Ordering::Relaxed);
                    }
                    if let Some(log) = &mut self.access {
                        log.sent += bytes.len() as u64;
                        if !bytes.is_empty()
                            && let Some(tracker) = &mut log.llm
                        {
                            tracker.chunk(bytes, log.start.elapsed());
                        }
                    }
                }
            }
            Poll::Ready(Some(Err(_))) => {
                if let Some(log) = &mut self.access {
                    log.status = 502;
                }
            }
            _ => {}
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
    let service = service_fn(move |raw: hyper::Request<Incoming>| {
        let rt = rt.clone();
        let listener = listener.clone();
        let sni = sni.clone();
        async move {
            let req = raw.map(Body::new);
            Ok::<_, Infallible>(process(rt, &listener, peer, sni.as_deref(), req).await)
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
async fn process(
    rt: Arc<Runtime>,
    l: &Listener,
    peer: SocketAddr,
    sni: Option<&str>,
    req: Request,
) -> Response {
    let mut log = Access {
        metrics: rt.metrics.clone(),
        _active: rt.metrics.enter(),
        start: Instant::now(),
        method: req.method().to_string(),
        route: "<unmatched>".into(),
        service: String::new(),
        llm: None,
        upstream: String::new(),
        status: 499,
        received: Arc::new(AtomicU64::new(0)),
        sent: 0,
    };
    let req = req.map(|body| {
        if body.is_end_stream() {
            body
        } else {
            Body::new(Measured {
                body,
                received: Some(log.received.clone()),
                access: None,
            })
        }
    });
    let response = dispatch(rt, l, peer, sni, req, &mut log).await;
    log.status = response.status().as_u16();
    response.map(|body| {
        Body::new(Measured {
            body,
            access: Some(log),
            received: None,
        })
    })
}
fn authority(req: &Request) -> Option<Authority> {
    let header = match req.headers().get(HOST) {
        Some(v) => Some(v.to_str().ok()?.parse::<Authority>().ok()?),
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
    Some(a)
}
async fn dispatch(
    rt: Arc<Runtime>,
    l: &Listener,
    peer: SocketAddr,
    sni: Option<&str>,
    mut req: Request,
    log: &mut Access,
) -> Response {
    let Some(authority) = authority(&req) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let host = authority.host().trim_end_matches('.');
    if sni.is_some_and(|name| !name.trim_end_matches('.').eq_ignore_ascii_case(host)) {
        return StatusCode::MISDIRECTED_REQUEST.into_response();
    }
    let Ok(path) = routing::normalize_path(req.uri().path()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let snap = rt.snapshot();
    let cfg = snap.config.clone();
    let Some(route) = snap.index.find(&cfg, &l.id, host, &path, &req) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let service = snap.index.service(&cfg, &route.service_id);
    log.route = route.id.clone();
    if let Some(service) = service {
        log.service.clone_from(&service.id);
        if !snap.index.allows(&service.id, peer.ip()) {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    drop(snap);
    let origin = (!route.policy_ids.is_empty())
        .then(|| policy::origin(req.headers()))
        .flatten();
    let mut response = match rt.policies.apply(&cfg, route, peer, &mut req) {
        Err(res) => res,
        Ok(()) => {
            let mut rewritten = routing::rewrite(route, &path);
            if let Some(q) = req.uri().query() {
                rewritten.push('?');
                rewritten.push_str(q);
            }
            let Ok(uri) = rewritten.parse() else {
                return StatusCode::BAD_REQUEST.into_response();
            };
            if !req.headers().contains_key(HOST)
                && let Ok(h) = HeaderValue::from_str(authority.as_str())
            {
                req.headers_mut().insert(HOST, h);
            }
            *req.uri_mut() = uri;
            match route.action.as_str() {
                "proxy" => {
                    let Some(service) = service else {
                        return StatusCode::BAD_GATEWAY.into_response();
                    };
                    let observation = service.llm.then(|| rt.llm.clone());
                    let (res, target) =
                        proxy::forward(rt, service, req, peer, l.protocol == "https").await;
                    if let Some(registry) = observation {
                        log.llm = Some(Box::new(registry.start(&service.id, res.headers())));
                    }
                    log.upstream = target;
                    res
                }
                "static" => files::serve(&rt.sites, route, req).await,
                "redirect" => (
                    StatusCode::from_u16(routing::redirect_code(route))
                        .unwrap_or(StatusCode::TEMPORARY_REDIRECT),
                    [(LOCATION, route.redirect.as_str())],
                )
                    .into_response(),
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
    };
    policy::after(&cfg, route, origin.as_ref(), &mut response);
    response
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn host_and_authority_agree() {
        let req = Request::builder()
            .uri("https://demo.example/x")
            .header(HOST, "another.example")
            .body(Body::empty())
            .unwrap();
        assert!(authority(&req).is_none());
        let req = Request::builder()
            .uri("https://demo.example/x")
            .body(Body::empty())
            .unwrap();
        assert_eq!(authority(&req).unwrap().host(), "demo.example");
    }
}
