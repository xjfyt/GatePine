//! One connected upstream socket per client and listener. UDP permits multiple
//! responses, so the mapping lasts until idle or listener cancellation.
use super::*;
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

struct Packet {
    data: Vec<u8>,
    _permit: OwnedSemaphorePermit,
}

fn enqueue(sender: &mpsc::Sender<Packet>, budget: &Arc<Semaphore>, data: &[u8]) -> bool {
    let Ok(slot) = sender.try_reserve() else {
        return false;
    };
    let Ok(permit) = budget
        .clone()
        .try_acquire_many_owned(data.len().max(1) as u32)
    else {
        return false;
    };
    slot.send(Packet {
        data: data.to_vec(),
        _permit: permit,
    });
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
    let dropped = |status| {
        rt.metrics
            .record("<udp-drop>", "UDP", status, Duration::ZERO, "", 0, 0)
    };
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
            dropped(502);
            sleep(Duration::from_millis(50)).await;
            continue;
        };
        if let Some(sender) = sessions.get(&peer) {
            if enqueue(sender, &budget, &buf[..n]) {
                continue;
            }
            if !sender.is_closed() {
                dropped(429);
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
            dropped(503);
            continue;
        }
        let Ok(permit) = rt.capacity.clone().try_acquire_owned() else {
            dropped(503);
            continue;
        };
        let (tx, rx) = mpsc::channel(QUEUE_PER_PEER);
        if !enqueue(&tx, &budget, &buf[..n]) {
            dropped(429);
            continue;
        }
        sessions.insert(peer, tx);
        let socket = socket.clone();
        let rt = rt.clone();
        let stop = stop.clone();
        tasks.spawn(async move {
            let _permit = permit;
            let _active = rt.metrics.enter();
            let start = Instant::now();
            let mut session = Session::default();
            let run = async {
                let (upstream, idle) = session.connect(&rt, &listener, "", peer, connect).await?;
                exchange(&socket, peer, &upstream, rx, idle, &mut session)
                    .await
                    .map_err(|_| 502u16)
            };
            let status = tokio::select! {
                _ = stop.cancelled() => 499,
                result = run => result.map_or_else(|status| status, |()| 200),
            };
            session.record(&rt, "UDP", status, start);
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

async fn exchange(
    downstream: &UdpSocket,
    peer: SocketAddr,
    upstream: &UdpSocket,
    mut requests: mpsc::Receiver<Packet>,
    idle: Duration,
    session: &mut Session,
) -> io::Result<()> {
    let timer = sleep(idle);
    tokio::pin!(timer);
    loop {
        tokio::select! {
            _ = &mut timer => return Ok(()),
            request = requests.recv() => {
                let Some(packet) = request else { return Ok(()) };
                let sent = timeout(idle, upstream.send(&packet.data)).await??;
                session.bytes_in += sent as u64;
            },
            available = async {
                upstream.readable().await?;
                downstream.writable().await
            } => {
                available?;
                let sent = REPLIES.with(|buffer| {
                    let mut buf = buffer.borrow_mut();
                    let n = upstream.try_recv(&mut buf)?;
                    downstream.try_send_to(&buf[..n], peer)
                });
                match sent {
                    Ok(n) => session.bytes_out += n as u64,
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                    Err(e) => return Err(e),
                }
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
        let exchange = exchange(
            &downstream,
            peer,
            &upstream,
            rx,
            Duration::from_millis(100),
            &mut session,
        );
        let replies = async {
            let mut buf = [0u8; 16];
            let (n, sender) = server.recv_from(&mut buf).await.unwrap();
            assert_eq!(&buf[..n], b"query");
            for payload in [b"one", b"two"] {
                server.send_to(payload, sender).await.unwrap();
                let (n, from) = client.recv_from(&mut buf).await.unwrap();
                assert_eq!(from, downstream.local_addr().unwrap());
                assert_eq!(&buf[..n], payload);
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
    }
}
