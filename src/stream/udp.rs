//! One connected upstream socket per client and listener. UDP permits multiple
//! responses, so the mapping lasts until idle or listener cancellation.
use super::*;
use crate::metrics::SessionKind;
use std::{
    cell::RefCell,
    collections::HashMap,
    net::{Ipv4Addr, Ipv6Addr},
};
use tokio::{
    net::UdpSocket,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc},
    task::JoinSet,
    time::sleep,
};
use tokio_util::sync::CancellationToken;

const DEFAULT_SESSIONS: usize = 1024;
const QUEUE_PER_PEER: usize = 8;
const QUEUE_BYTES: usize = 4 * 1024 * 1024;
const BUFFER: usize = 65536;
const REPLY_WAIT: Duration = Duration::from_millis(100);

fn dropped(metrics: &Metrics, status: u16, reason: &'static str) {
    metrics.record_target_at(
        "<udp-drop>",
        "UDP",
        status,
        Duration::ZERO,
        "",
        0,
        0,
        "",
        Trace {
            reason,
            ..Trace::default()
        },
    );
}

struct Packet {
    data: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

impl Packet {
    fn reserve(budget: &Arc<Semaphore>, data: &[u8]) -> Option<Self> {
        let permit = budget
            .clone()
            .try_acquire_many_owned(data.len().max(1) as u32)
            .ok()?;
        Some(Self {
            data: data.to_vec(),
            _permit: permit,
        })
    }
}

fn enqueue(sender: &mpsc::Sender<Packet>, budget: &Arc<Semaphore>, data: &[u8]) -> bool {
    let Ok(slot) = sender.try_reserve() else {
        return false;
    };
    let Some(packet) = Packet::reserve(budget, data) else {
        return false;
    };
    slot.send(packet);
    true
}

pub async fn udp(
    rt: Arc<Runtime>,
    listener_id: String,
    socket: UdpSocket,
    stop: CancellationToken,
) {
    let socket = Arc::new(socket);
    let mut sessions = HashMap::<SocketAddr, mpsc::Sender<Packet>>::new();
    let mut tasks = JoinSet::<SocketAddr>::new();
    let budget = Arc::new(Semaphore::new(QUEUE_BYTES));
    let mut buf = vec![0; BUFFER];
    loop {
        let datagram = tokio::select! {
            biased;
            _ = stop.cancelled() => break,
            result = tasks.join_next(), if !tasks.is_empty() => {
                match result {
                    Some(Ok(peer)) => {
                        if sessions.get(&peer).is_some_and(mpsc::Sender::is_closed) {
                            sessions.remove(&peer);
                        }
                    },
                    Some(Err(err)) => {
                        tracing::warn!(error = %err, "UDP session stopped unexpectedly");
                        sessions.retain(|_, sender| !sender.is_closed());
                    },
                    None => {}
                }
                continue;
            },
            data = socket.recv_from(&mut buf) => data
        };
        let Ok((n, peer)) = datagram else {
            dropped(&rt.metrics, 502, "udp_receive_error");
            sleep(Duration::from_millis(50)).await;
            continue;
        };
        if let Some(sender) = sessions.get(&peer) {
            if enqueue(sender, &budget, &buf[..n]) {
                continue;
            }
            if !sender.is_closed() {
                dropped(&rt.metrics, 429, "udp_queue_full");
                continue;
            }
            // The previous mapping expired before join_next observed it.
            sessions.remove(&peer);
        }
        let Some(listener) = rt
            .config()
            .listeners
            .iter()
            .find(|l| l.id == listener_id && l.protocol == "udp")
            .cloned()
        else {
            break;
        };
        let limit = match listener.max_connections {
            0 => DEFAULT_SESSIONS,
            n => n,
        };
        if sessions.len() >= limit {
            dropped(&rt.metrics, 503, "udp_session_limit");
            continue;
        }
        let Ok(permit) = rt.capacity.clone().try_acquire_owned() else {
            dropped(&rt.metrics, 503, "udp_session_limit");
            continue;
        };
        let (tx, rx) = mpsc::channel(QUEUE_PER_PEER);
        if !enqueue(&tx, &budget, &buf[..n]) {
            dropped(&rt.metrics, 429, "udp_queue_full");
            continue;
        }
        sessions.insert(peer, tx);
        let socket = socket.clone();
        let rt = rt.clone();
        let stop = stop.clone();
        let budget = budget.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let _active = rt.metrics.enter();
            let _session = rt.metrics.session(SessionKind::Udp);
            let start = Instant::now();
            let mut session = Session::default();
            let run = async {
                let (upstream, idle) = session.connect(&rt, &listener, "", peer, connect).await?;
                let downstream = Downstream {
                    socket: &socket,
                    peer,
                    budget: &budget,
                    metrics: &rt.metrics,
                };
                exchange(downstream, &upstream, rx, idle, &mut session)
                    .await
                    .map_err(|_| 502u16)
            };
            let status = tokio::select! {
                _ = stop.cancelled() => 499,
                result = run => result.map_or_else(|status| status, |()| 200),
            };
            session.record(&rt.metrics, "UDP", status, start);
            peer
        });
    }
    stop.cancel();
    while tasks.join_next().await.is_some() {}
}

async fn connect(addresses: Vec<SocketAddr>) -> io::Result<UdpSocket> {
    let mut last = io::Error::from(io::ErrorKind::AddrNotAvailable);
    for addr in addresses {
        let bind = match addr {
            SocketAddr::V4(_) => SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0)),
            SocketAddr::V6(_) => SocketAddr::from((Ipv6Addr::UNSPECIFIED, 0)),
        };
        match async {
            let socket = UdpSocket::bind(bind).await?;
            socket.connect(addr).await?;
            Ok(socket)
        }
        .await
        {
            Ok(socket) => return Ok(socket),
            Err(err) => last = err,
        }
    }
    Err(last)
}

thread_local! {
    // Avoid allocating a 64 KiB receive buffer for every idle client.
    static REPLIES: RefCell<Vec<u8>>=RefCell::new(vec![0;BUFFER]);
}

struct Downstream<'a> {
    socket: &'a UdpSocket,
    peer: SocketAddr,
    budget: &'a Arc<Semaphore>,
    metrics: &'a Metrics,
}

enum Reply {
    Sent(usize),
    Retry(Packet),
    Full,
}

// The thread-local scratch buffer can be reused as soon as we yield. Keep a
// private copy only if the datagram has already been consumed and a local
// write would block. No duplicate sends after successful handoff to the OS.
fn try_reply(
    data: &[u8],
    budget: &Arc<Semaphore>,
    send: impl FnOnce(&[u8]) -> io::Result<usize>,
) -> io::Result<Reply> {
    match send(data) {
        Ok(n) if n == data.len() => Ok(Reply::Sent(n)),
        Ok(_) => Err(io::ErrorKind::WriteZero.into()),
        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
            Ok(Packet::reserve(budget, data).map_or(Reply::Full, Reply::Retry))
        }
        Err(e) => Err(e),
    }
}

async fn finish_reply<F: Future<Output = io::Result<usize>>>(
    reply: Reply,
    metrics: &Metrics,
    idle_deadline: Instant,
    retry: impl FnOnce(Vec<u8>) -> F,
) -> io::Result<Option<usize>> {
    match reply {
        Reply::Sent(n) => return Ok(Some(n)),
        Reply::Full => dropped(metrics, 429, "udp_reply_budget"),
        Reply::Retry(packet) => {
            let n = packet.data.len();
            let deadline = idle_deadline.min(Instant::now() + REPLY_WAIT);
            // Keep ownership of the reservation here. An async closure using
            // only packet.data could drop its other fields before awaiting.
            let result = tokio::time::timeout_at(deadline, retry(packet.data)).await;
            drop(packet._permit);
            match result {
                Ok(Ok(sent)) if sent == n => return Ok(Some(n)),
                Ok(Ok(_)) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(Err(error)) => return Err(error),
                Err(_) => dropped(metrics, 504, "udp_reply_timeout"),
            }
        }
    }
    Ok(None)
}

async fn exchange(
    downstream: Downstream<'_>,
    upstream: &UdpSocket,
    mut requests: mpsc::Receiver<Packet>,
    idle: Duration,
    session: &mut Session,
) -> io::Result<()> {
    let (mut input, mut output) = session.counters(downstream.metrics);
    let timer = sleep(idle);
    tokio::pin!(timer);
    loop {
        tokio::select! {
            _ = &mut timer => return Ok(()),
            request = requests.recv() => {
                let Some(packet) = request else { return Ok(()) };
                let sent = timeout(idle, upstream.send(&packet.data)).await??;
                input(sent as u64);
            },
            available = upstream.readable() => {
                available?;
                let reply = REPLIES.with(|buffer| {
                    let mut buf = buffer.borrow_mut();
                    let n = upstream.try_recv(&mut buf)?;
                    try_reply(&buf[..n], downstream.budget, |data| {
                        downstream.socket.try_send_to(data, downstream.peer)
                    })
                });
                let reply = match reply {
                    // Only a false-positive read readiness remains here.
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    other => other?,
                };
                let sent = finish_reply(reply, downstream.metrics, timer.deadline(), |data| async move {
                    downstream.socket.send_to(&data, downstream.peer).await
                }).await?;
                let Some(n) = sent else { continue };
                output(n as u64);
            }
        }
        if let Some(deadline) = Instant::now().checked_add(idle) {
            timer.as_mut().reset(deadline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn queues_bound_both_datagrams_and_bytes() {
        let (tx, mut rx) = mpsc::channel(2);
        let bytes = Arc::new(Semaphore::new(3));
        assert!(enqueue(&tx, &bytes, b"abc"));
        assert!(!enqueue(&tx, &bytes, b"x"));
        drop(rx.try_recv().unwrap());
        assert!(enqueue(&tx, &bytes, b""));
        assert!(enqueue(&tx, &bytes, b"a"));
        assert!(!enqueue(&tx, &bytes, b"b"));
        drop(rx);
        assert_eq!(bytes.available_permits(), 3);
    }

    fn blocked(data: &[u8], budget: &Arc<Semaphore>) -> Reply {
        try_reply(data, budget, |_| Err(io::ErrorKind::WouldBlock.into())).unwrap()
    }

    #[tokio::test]
    async fn downstream_would_block_retries_the_same_datagram_once() {
        let budget = Arc::new(Semaphore::new(4));
        let metrics = Metrics::new();
        let mut data = *b"ping";
        let reply = blocked(&data, &budget);
        data.fill(0);
        assert_eq!(budget.available_permits(), 0);
        let deadline = Instant::now() + Duration::from_secs(1);
        let n = finish_reply(reply, &metrics, deadline, |data| async move {
            assert_eq!(data, b"ping");
            Ok(data.len())
        })
        .await
        .unwrap();
        assert_eq!(n, Some(4));
        assert_eq!(budget.available_permits(), 4);
        let reply = try_reply(&data, &budget, |bytes| Ok(bytes.len())).unwrap();
        let n = finish_reply(reply, &metrics, deadline, |_| async {
            panic!("duplicate send")
        })
        .await
        .unwrap();
        assert_eq!(n, Some(4));
        assert_eq!(metrics.snapshot()["requests"], 0);
    }

    #[tokio::test]
    async fn reply_budget_is_shared_with_requests_and_drop_reasons_are_counted() {
        let budget = Arc::new(Semaphore::new(1));
        let metrics = Metrics::new();
        let (tx, rx) = mpsc::channel(1);
        assert!(enqueue(&tx, &budget, b"x"));
        let deadline = Instant::now() + Duration::from_secs(1);
        let full = blocked(b"", &budget);
        assert!(
            finish_reply(full, &metrics, deadline, |_| async { panic!("no budget") })
                .await
                .unwrap()
                .is_none()
        );
        drop(rx);
        let entry = &metrics.snapshot()["logs"][0];
        assert_eq!(entry["route"], "<udp-drop>");
        assert_eq!(entry["reason"], "udp_reply_budget");
        assert_eq!(entry["status"], 429);
        let blocked = blocked(b"", &budget);
        assert_eq!(budget.available_permits(), 0);
        let soon = Instant::now() + Duration::from_millis(1);
        assert!(
            finish_reply(blocked, &metrics, soon, |_| std::future::pending())
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(budget.available_permits(), 1);
        let view = metrics.snapshot();
        assert_eq!(view["requests"], 2);
        assert_eq!(view["bytesOut"], 0);
        assert_eq!(view["http"]["samples"], 0);
        assert!(
            view["sessions"]
                .as_array()
                .unwrap()
                .iter()
                .all(|row| row["completed"] == 0)
        );
        assert_eq!(view["logs"][0]["reason"], "udp_reply_timeout");
        assert_eq!(view["logs"][0]["status"], 504);
    }

    #[tokio::test]
    async fn cancelling_pending_reply_releases_permit_and_does_not_report_a_timeout() {
        let budget = Arc::new(Semaphore::new(4));
        let metrics = Metrics::new();
        let reply = blocked(b"data", &budget);
        let deadline = Instant::now() + Duration::from_secs(1);
        {
            let send = finish_reply(reply, &metrics, deadline, |_| std::future::pending());
            tokio::pin!(send);
            assert!(futures_util::poll!(&mut send).is_pending());
            assert_eq!(budget.available_permits(), 0);
        }
        assert_eq!(budget.available_permits(), 4);
        assert_eq!(metrics.snapshot()["requests"], 0);
    }

    #[test]
    fn fatal_or_partial_send_never_retransmits() {
        let budget = Arc::new(Semaphore::new(4));
        for error in [io::ErrorKind::ConnectionRefused, io::ErrorKind::WriteZero] {
            let result = try_reply(b"data", &budget, |_| {
                if error == io::ErrorKind::WriteZero {
                    Ok(1)
                } else {
                    Err(error.into())
                }
            });
            assert!(matches!(result, Err(e) if e.kind() == error));
        }
        assert_eq!(budget.available_permits(), 4);
    }

    #[tokio::test]
    async fn multiple_replies_share_one_session_then_expire() {
        let downstream = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let upstream = connect(vec![server.local_addr().unwrap()]).await.unwrap();
        let peer = client.local_addr().unwrap();
        let (tx, rx) = mpsc::channel(2);
        assert!(enqueue(&tx, &Arc::new(Semaphore::new(8)), b"query"));
        let mut session = Session::default();
        let budget = Arc::new(Semaphore::new(8));
        let metrics = Metrics::new();
        let start = Instant::now();
        let exchange = exchange(
            Downstream {
                socket: &downstream,
                peer,
                budget: &budget,
                metrics: &metrics,
            },
            &upstream,
            rx,
            Duration::from_millis(100),
            &mut session,
        );
        let replies = async {
            let mut buf = [0u8; 16];
            let (n, sender) = server.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], b"query");
            let mut received = 0;
            for payload in [b"one".as_slice(), b"", b"two"] {
                server.send_to(payload, sender).await.unwrap();
                let (n, from) = client.recv_from(&mut buf).await.unwrap();
                assert_eq!(from, downstream.local_addr().unwrap());
                assert_eq!(&buf[..n], payload);
                received += n;
                let live = metrics.snapshot();
                assert_eq!(live["requests"], 0);
                assert_eq!(live["bytesIn"], 5);
                assert_eq!(live["bytesOut"], received);
            }
        };
        timeout(Duration::from_secs(2), async {
            tokio::try_join!(exchange, async {
                replies.await;
                Ok(())
            })
        })
        .await
        .unwrap()
        .unwrap();
        assert_eq!((session.bytes_in, session.bytes_out), (5, 6));
        session.record(&metrics, "UDP", 200, start);
        let complete = metrics.snapshot();
        assert_eq!(complete["requests"], 1);
        assert_eq!(complete["bytesIn"], 5);
        assert_eq!(complete["bytesOut"], 6);
    }
}
