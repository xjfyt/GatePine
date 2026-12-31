//! HTTP/1 has one in-flight exchange per connection. Drive Hyper in the calling
//! task through the response head. A complete frame can be handed straight back
//! to the pool. Only an unfinished, potentially duplex upload needs a task.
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
    sync::{Arc, Mutex, Weak},
    task::{Context, Poll, Waker},
    time::{Duration, Instant},
};
use tokio::{
    net::TcpStream,
    sync::{OwnedSemaphorePermit, Semaphore},
};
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

// A burst permit belongs only to an idle entry, never to a request or
// socket in use. Checkout, expiration and eviction all return it by drop.
struct Idle {
    since: Instant,
    socket: Socket,
    burst: Option<OwnedSemaphorePermit>,
}
const MAX_BURST_PER_POOL: usize = 32;

pub(super) struct Pool {
    connector: HttpConnector<Resolver>,
    target: Uri,
    host: HeaderValue,
    limit: usize,
    burst: Option<Arc<Semaphore>>,
    idle: Mutex<Vec<Idle>>,
}

impl Pool {
    pub(super) fn new(
        connector: HttpConnector<Resolver>,
        target: Uri,
        host: HeaderValue,
        limit: usize,
        burst: Option<Arc<Semaphore>>,
    ) -> Self {
        Self {
            connector,
            target,
            host,
            limit,
            burst,
            idle: Mutex::default(),
        }
    }

    fn idle(&self) -> std::sync::MutexGuard<'_, Vec<Idle>> {
        self.idle.lock().unwrap_or_else(|err| err.into_inner())
    }

    pub(super) fn sweep(&self, now: Instant) {
        let mut idle = self.idle();
        idle.retain_mut(|entry| now.duration_since(entry.since) < IDLE && entry.socket.available());
        // Removal of an older entry can promote a borrowed slot to the base set.
        for entry in idle.iter_mut().take(self.limit) {
            entry.burst = None;
        }
    }

    fn checkout(&self) -> Option<Socket> {
        loop {
            let Idle {
                since, mut socket, ..
            } = self.idle().pop()?;
            if since.elapsed() < IDLE && socket.available() {
                return Some(socket);
            }
        }
    }

    fn recycle(&self, mut socket: Socket) {
        if socket.available() {
            let mut idle = self.idle();
            let burst = if idle.len() < self.limit {
                None
            } else {
                let Some(budget) = &self.burst else { return };
                if idle.len() >= self.limit + MAX_BURST_PER_POOL {
                    return;
                }
                let Ok(permit) = budget.clone().try_acquire_owned() else {
                    return;
                };
                Some(permit)
            };
            idle.push(Idle {
                since: Instant::now(),
                socket,
                burst,
            });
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

        let bodyless = request.body().is_end_stream();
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
        if bodyless {
            // Drive a download on the downstream task. When the consumer
            // stops reading, upstream reads stop too, without a queue/task.
            return Ok(response.map(|body| {
                Body::new(Download {
                    body,
                    complete: false,
                    socket: Some(socket),
                    pool: Arc::downgrade(self),
                })
            }));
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

struct Download {
    body: Incoming,
    // A chunked Incoming can still have an unknown length after the terminal
    // frame. Only a parsed trailer or clean end proves this download finished.
    complete: bool,
    socket: Option<Socket>,
    // Eviction or a DNS cutover must release unrelated idle sockets even
    // when this response remains open for hours. The stream owns its socket.
    pool: Weak<Pool>,
}

impl Drop for Download {
    fn drop(&mut self) {
        // Hyper need not poll again after it receives the last declared byte.
        // An incomplete body, in contrast, must never reenter the idle pool.
        if self.is_end_stream()
            && let Some(socket) = self.socket.take()
            && let Some(pool) = self.pool.upgrade()
        {
            pool.recycle(socket);
        }
    }
}
impl HttpBody for Download {
    type Data = Bytes;
    type Error = hyper::Error;
    fn is_end_stream(&self) -> bool {
        self.complete || self.body.is_end_stream()
    }
    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.complete {
            return Poll::Ready(None);
        }
        let mut frame = Pin::new(&mut self.body).poll_frame(cx);
        if frame.is_pending()
            && let Some(socket) = self.socket.as_mut()
        {
            if socket.driver.as_mut().poll(cx).is_ready() {
                self.socket = None;
            }
            // The driver may have satisfied the pending read or sent the
            // terminal error on Hyper's body channel, even after an EOF.
            frame = Pin::new(&mut self.body).poll_frame(cx);
        }
        match &frame {
            Poll::Ready(Some(Err(_))) => self.socket = None,
            Poll::Ready(None) => self.complete = true,
            // A downstream HTTP/1 writer may stop polling after trailers.
            Poll::Ready(Some(Ok(last))) if last.is_trailers() => self.complete = true,
            _ => {}
        }
        frame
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
    async fn a_download_survives_eviction_without_pinning_other_idle_sockets() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::time::timeout;
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let pool = Arc::new(Pool::new(
            HttpConnector::new_with_resolver(Resolver::default()),
            format!("http://{}/", origin.local_addr().unwrap())
                .parse()
                .unwrap(),
            HeaderValue::from_static("origin.test"),
            2,
            None,
        ));
        let first = pool.connect().await.unwrap();
        let mut idle = origin.accept().await.unwrap().0;
        let second = pool.connect().await.unwrap();
        let mut sending = origin.accept().await.unwrap().0;
        pool.recycle(first);
        pool.recycle(second);
        let read_head = async {
            let mut data = [0; 256];
            let mut used = 0;
            while !data[..used].ends_with(b"\r\n\r\n") {
                let n = sending.read(&mut data[used..]).await.unwrap();
                assert_ne!(n, 0);
                used += n;
            }
            sending
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nA")
                .await
                .unwrap();
        };
        let request = Request::builder().uri("/").body(Body::empty()).unwrap();
        let (response, ()) = timeout(Duration::from_secs(3), async {
            tokio::join!(pool.request(request), read_head)
        })
        .await
        .unwrap();
        let body = response.unwrap().into_body();
        let weak = Arc::downgrade(&pool);
        drop(pool);
        assert!(weak.upgrade().is_none());
        let mut byte = [0];
        assert_eq!(
            timeout(Duration::from_secs(2), idle.read(&mut byte))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        sending.write_all(b"BCD").await.unwrap();
        let result = timeout(Duration::from_secs(2), axum::body::to_bytes(body, 4))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(&result[..], b"ABCD");
    }

    #[tokio::test]
    async fn burst_slots_are_shared_and_returned_on_checkout_expiry_and_drop() {
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let budget = Arc::new(Semaphore::new(1));
        let pool = || {
            Pool::new(
                HttpConnector::new_with_resolver(Resolver::default()),
                format!("http://{}/", origin.local_addr().unwrap())
                    .parse()
                    .unwrap(),
                HeaderValue::from_static("origin.test"),
                1,
                Some(budget.clone()),
            )
        };
        let (a, b) = (pool(), pool());
        let mut peers = Vec::new();
        for p in [&a, &a, &b, &b] {
            let socket = p.connect().await.unwrap();
            peers.push(origin.accept().await.unwrap().0);
            p.recycle(socket);
        }
        assert_eq!((a.idle().len(), b.idle().len()), (2, 1));
        assert_eq!(budget.available_permits(), 0);
        let socket = a.checkout().unwrap();
        assert_eq!(budget.available_permits(), 1);
        a.recycle(socket);
        assert_eq!(budget.available_permits(), 0);
        let now = Instant::now();
        a.idle()[0].since = now - IDLE;
        a.sweep(now);
        assert_eq!(a.idle().len(), 1);
        assert_eq!(budget.available_permits(), 1);
        let socket = b.connect().await.unwrap();
        peers.push(origin.accept().await.unwrap().0);
        b.recycle(socket);
        assert_eq!(budget.available_permits(), 0);
        drop(b);
        assert_eq!(budget.available_permits(), 1);
    }

    #[tokio::test]
    async fn burst_is_limited_even_with_spare_global_capacity() {
        let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let budget = Arc::new(Semaphore::new(256));
        let pool = Pool::new(
            HttpConnector::new_with_resolver(Resolver::default()),
            format!("http://{}/", origin.local_addr().unwrap())
                .parse()
                .unwrap(),
            HeaderValue::from_static("origin.test"),
            32,
            Some(budget.clone()),
        );
        let mut peers = Vec::new();
        for _ in 0..66 {
            let socket = pool.connect().await.unwrap();
            peers.push(origin.accept().await.unwrap().0);
            pool.recycle(socket);
        }
        assert_eq!(pool.idle().len(), 64);
        assert_eq!(budget.available_permits(), 224);
        pool.sweep(Instant::now() + IDLE);
        assert_eq!(budget.available_permits(), 256);
    }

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
            None,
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

#[cfg(test)]
mod chunk_tests;
