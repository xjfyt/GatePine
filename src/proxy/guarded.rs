//! Pull-driven idle deadlines. A downstream that stops pulling does not start a
//! new wait interval. If the executor polls late, available data always wins.
use crate::pool::{Flight, NodeFlight};
use axum::{
    body::{Body, Bytes},
    response::Response,
};
use http_body::{Body as HttpBody, Frame, SizeHint};
use std::{
    error::Error,
    fmt,
    pin::Pin,
    task::{Context, Poll},
    time::Duration,
};
use tokio::time::{Instant, Sleep, sleep};

#[derive(Debug)]
pub(crate) struct IdleTimeout;
impl fmt::Display for IdleTimeout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("upstream response body stalled")
    }
}
impl Error for IdleTimeout {}

pub(crate) fn is_idle_timeout(error: &axum::Error) -> bool {
    let mut cause: &(dyn Error + 'static) = error;
    loop {
        if cause.is::<IdleTimeout>() {
            return true;
        }
        let Some(next) = cause.source() else {
            return false;
        };
        cause = next;
    }
}

pub(super) struct Slots {
    pub service: Option<Flight>,
    pub node: Option<NodeFlight>,
}

pub(super) fn wrap(response: Response, slot: Slots, idle_ms: u64) -> Response {
    response.map(|body| {
        Body::new(Guarded {
            body,
            slot: Some(slot),
            interval: Duration::from_millis(idle_ms),
            timer: None,
            waiting: false,
        })
    })
}

struct Guarded {
    body: Body,
    slot: Option<Slots>,
    interval: Duration,
    timer: Option<Pin<Box<Sleep>>>,
    waiting: bool,
}

impl Guarded {
    fn expired(&mut self, cx: &mut Context<'_>) -> bool {
        if self.interval.is_zero() {
            return false;
        }
        // Allocate at most one timer per stream, only after the first stall.
        // Re-arm on demand rather than on the preceding chunk's arrival.
        if !self.waiting {
            if let Some(timer) = self.timer.as_mut() {
                timer.as_mut().reset(Instant::now() + self.interval);
            }
            self.waiting = true;
        }
        self.timer
            .get_or_insert_with(|| Box::pin(sleep(self.interval)))
            .as_mut()
            .poll(cx)
            .is_ready()
    }
}

impl HttpBody for Guarded {
    type Data = Bytes;
    type Error = axum::Error;

    fn is_end_stream(&self) -> bool {
        self.slot.is_none() || self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if self.slot.is_none() {
            return Poll::Ready(None);
        }
        let frame = Pin::new(&mut self.body).poll_frame(cx);
        match &frame {
            Poll::Ready(None | Some(Err(_))) => {
                self.slot.take();
            }
            Poll::Ready(Some(Ok(_))) if self.body.is_end_stream() => {
                self.slot.take();
            }
            Poll::Ready(Some(Ok(chunk)))
                if chunk.data_ref().is_none_or(|data| !data.is_empty()) =>
            {
                self.waiting = false;
            }
            _ if self.expired(cx) => {
                if let Some(slot) = self.slot.take()
                    && let Some(service) = slot.service
                {
                    service.idle_timeout();
                }
                // Do not return a half-consumed HTTP/1 socket to the idle pool.
                self.body = Body::empty();
                return Poll::Ready(Some(Err(axum::Error::new(IdleTimeout))));
            }
            _ => {}
        }
        frame
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        model::{Config, Service},
        pool::Pool,
    };
    use futures_util::{FutureExt, stream};
    use http_body_util::BodyExt;
    use std::convert::Infallible;
    use tokio::sync::mpsc;

    fn response(body: Body, idle_ms: u64) -> (Pool, Config, Body) {
        let pool = Pool::new();
        let cfg = Config {
            services: vec![Service {
                id: "movies".into(),
                protocol: "http".into(),
                max_in_flight: 1,
                response_idle_ms: idle_ms,
                ..Default::default()
            }],
            ..Default::default()
        };
        pool.reconcile(&cfg);
        let slot = pool.admit(&cfg.services[0]).unwrap().unwrap();
        let body = wrap(
            Response::new(body),
            Slots {
                service: Some(slot),
                node: None,
            },
            idle_ms,
        )
        .into_body();
        (pool, cfg, body)
    }

    fn channel() -> (mpsc::UnboundedSender<Bytes>, Body) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let body = Body::from_stream(stream::poll_fn(move |cx| {
            rx.poll_recv(cx).map(|opt| opt.map(Ok::<_, Infallible>))
        }));
        (tx, body)
    }

    #[tokio::test]
    async fn stalled_body_aborts_upstream_and_counts_exactly_once() {
        let (tx, upstream) = channel();
        let (pool, cfg, mut body) = response(upstream, 5);
        tx.send(Bytes::from_static(b"start")).unwrap();
        assert!(body.frame().await.unwrap().is_ok());
        assert!(pool.admit(&cfg.services[0]).is_err());
        let err = tokio::time::timeout(Duration::from_secs(2), body.frame())
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        assert!(is_idle_timeout(&err));
        assert!(tx.is_closed());
        assert!(body.frame().await.is_none());
        let rows = pool.service_limits(&cfg);
        assert_eq!(rows[0]["idleTimeouts"], 1);
        assert_eq!(rows[0]["inFlight"], 0);
    }

    #[tokio::test]
    async fn downstream_backpressure_and_late_wakeup_do_not_expire_ready_data() {
        let (tx, upstream) = channel();
        let (pool, cfg, mut body) = response(upstream, 5);
        assert!(body.frame().now_or_never().is_none());
        tx.send(Bytes::from_static(b"one")).unwrap();
        sleep(Duration::from_millis(15)).await;
        assert_eq!(
            body.frame().await.unwrap().unwrap().into_data().unwrap(),
            "one"
        );
        sleep(Duration::from_millis(15)).await;
        // No pulls after "one". The first new poll starts a fresh deadline.
        assert!(body.frame().now_or_never().is_none());
        tx.send(Bytes::from_static(b"two")).unwrap();
        assert!(body.frame().await.unwrap().is_ok());
        drop(body);
        assert!(tx.is_closed());
        assert_eq!(pool.service_limits(&cfg)[0]["idleTimeouts"], 0);
        assert_eq!(pool.service_limits(&cfg)[0]["inFlight"], 0);
    }

    #[tokio::test]
    async fn terminal_frame_and_error_release_without_waiting_for_drop() {
        let (pool, cfg, mut body) = response(Body::from("body"), 0);
        assert_eq!(body.size_hint().exact(), Some(4));
        assert!(body.frame().await.unwrap().is_ok());
        assert!(body.is_end_stream());
        assert_eq!(pool.service_limits(&cfg)[0]["inFlight"], 0);

        let bad = Body::from_stream(stream::iter([Err::<Bytes, _>(std::io::Error::other(
            "end",
        ))]));
        let (pool, cfg, mut body) = response(bad, 0);
        assert!(!is_idle_timeout(&body.frame().await.unwrap().unwrap_err()));
        assert_eq!(pool.service_limits(&cfg)[0]["inFlight"], 0);
        assert_eq!(pool.service_limits(&cfg)[0]["idleTimeouts"], 0);
    }
}
