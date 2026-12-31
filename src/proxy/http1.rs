//! HTTP/1 has one in-flight exchange per connection. Drive Hyper in the calling
//! task through the response head. A complete frame can be handed straight back
//! to the pool. Only a still-streaming exchange needs an independent task.
use crate::pool::Resolver;
use anyhow::Result;
use axum::{
    body::{Body, Bytes},
    extract::Request,
    http::{HeaderValue, Uri, header::HOST},
    response::Response,
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use hyper::{
    body::Incoming,
    client::conn::http1::{Connection, SendRequest, handshake},
};
use hyper_util::{client::legacy::connect::HttpConnector, rt::TokioIo};
use std::{
    future::poll_fn,
    pin::{Pin, pin},
    sync::{Arc, Mutex},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};
use tokio::net::TcpStream;
use tokio_util::sync::{CancellationToken, DropGuard};
use tower::Service;

const IDLE: Duration = Duration::from_secs(30);

struct Socket {
    sender: SendRequest<Body>,
    driver: Pin<Box<Connection<TokioIo<TcpStream>, Body>>>,
}

impl Socket {
    // Check for EOF and unsolicited data before sending a new request. An idle
    // socket must not wake a previous downstream task on the next checkout.
    fn available(&mut self) -> bool {
        self.driver
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_pending()
            && self.sender.is_ready()
    }
}

pub(super) struct Pool {
    connector: HttpConnector<Resolver>,
    target: Uri,
    host: HeaderValue,
    limit: usize,
    idle: Mutex<Vec<(Instant, Socket)>>,
}

impl Pool {
    pub(super) fn new(
        connector: HttpConnector<Resolver>,
        target: Uri,
        host: HeaderValue,
        limit: usize,
    ) -> Self {
        Self {
            connector,
            target,
            host,
            limit,
            idle: Mutex::default(),
        }
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<(Instant, Socket)>> {
        self.idle.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub(super) fn sweep(&self, now: Instant) {
        self.idle()
            .retain_mut(|(since, socket)| now.duration_since(*since) < IDLE && socket.available());
    }

    fn checkout(&self) -> Option<Socket> {
        loop {
            let (since, mut socket) = self.idle().pop()?;
            if since.elapsed() < IDLE && socket.available() {
                return Some(socket);
            }
        }
    }

    fn recycle(&self, mut socket: Socket) {
        if socket.available() {
            let mut idle = self.idle();
            if idle.len() < self.limit {
                idle.push((Instant::now(), socket));
            }
        }
    }

    async fn connect(&self) -> Result<Socket> {
        let mut connector = self.connector.clone();
        poll_fn(|cx| connector.poll_ready(cx)).await?;
        let io = connector.call(self.target.clone()).await?;
        let (sender, driver) = handshake(io).await?;
        Ok(Socket {
            sender,
            driver: Box::pin(driver),
        })
    }

    pub(super) async fn request(self: &Arc<Self>, mut request: Request) -> Result<Response> {
        request.headers_mut().insert(HOST, self.host.clone());
        // A direct SendRequest writes the URI verbatim. Never send absolute form.
        if request.uri().authority().is_some() {
            let mut parts = http::uri::Parts::default();
            parts.path_and_query = request
                .uri()
                .path_and_query()
                .cloned()
                .or_else(|| Some(http::uri::PathAndQuery::from_static("/")));
            *request.uri_mut() = Uri::from_parts(parts)?;
        }
        let mut socket = match self.checkout() {
            Some(socket) => socket,
            None => self.connect().await?,
        };

        let mut closed = false;
        let response = {
            let mut response = pin!(socket.sender.send_request(request));
            poll_fn(|cx| {
                if !closed {
                    closed = socket.driver.as_mut().poll(cx).is_ready();
                }
                // Always poll the reply, even on graceful close. Hyper reports
                // send errors (including request body limits) through this channel.
                response.as_mut().poll(cx)
            })
            .await?
        };

        if closed {
            return Ok(response.map(Body::new));
        }
        if socket.sender.is_ready() {
            self.recycle(socket);
            return Ok(response.map(Body::new));
        }
        let cancel = CancellationToken::new();
        let guard = cancel.clone().drop_guard();
        let pool = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::select! {
                biased;
                _ = &mut socket.driver => {},
                result = socket.sender.ready() => {
                    if result.is_ok() && let Some(pool) = pool.upgrade() {
                        pool.recycle(socket);
                    }
                }
                _ = cancel.cancelled() => {},
            }
        });
        Ok(response.map(|body| {
            Body::new(Stream {
                body,
                _guard: guard,
            })
        }))
    }
}

// A client leaving an indefinitely quiet SSE stream must release the upstream
// socket even when there is no next frame to notice the receiver disappeared.
struct Stream {
    body: Incoming,
    _guard: DropGuard,
}

impl HttpBody for Stream {
    type Data = Bytes;
    type Error = hyper::Error;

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
        Pin::new(&mut self.body).poll_frame(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::net::TcpListener;

    #[tokio::test]
    async fn pool_enforces_idle_limit_and_expires_without_further_traffic() {
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}/", origin.local_addr().unwrap())
            .parse()
            .unwrap();
        let pool = Pool::new(
            HttpConnector::new_with_resolver(Resolver::default()),
            target,
            HeaderValue::from_static("origin.test"),
            1,
        );
        let a = pool.connect().await.unwrap();
        let b = pool.connect().await.unwrap();
        let (_peer_a, _) = origin.accept().await.unwrap();
        let (_peer_b, _) = origin.accept().await.unwrap();
        pool.recycle(a);
        pool.recycle(b);
        assert_eq!(pool.idle().len(), 1);
        pool.sweep(Instant::now() + IDLE);
        assert!(pool.idle().is_empty());
    }
}
