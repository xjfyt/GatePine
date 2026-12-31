use super::*;
use crate::metrics::{MeasuredWriter, SessionKind};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpStream,
    time::sleep,
};

pub async fn tcp(rt: Arc<Runtime>, listener: Listener, mut socket: TcpStream, peer: SocketAddr) {
    let _guard = rt.metrics.enter();
    let start = Instant::now();
    let mut session = Session::default();
    let (protocol, kind) = if listener.protocol == "tls" {
        ("TLS", SessionKind::Tls)
    } else {
        ("TCP", SessionKind::Tcp)
    };
    let _session = rt.metrics.session(kind);
    let status = forward(&rt, &listener, &mut socket, peer, &mut session)
        .await
        .map_or_else(|status| status, |()| 200);
    session.record(&rt.metrics, protocol, status, start);
}

async fn forward(
    rt: &Runtime,
    listener: &Listener,
    socket: &mut TcpStream,
    peer: SocketAddr,
    session: &mut Session,
) -> Result<(), u16> {
    let (mut upstream, idle, wire) = tokio::select! {
        biased;
        _ = rt.cancel.cancelled() => return Err(499),
        result = open(rt, listener, socket, peer, session) => result?,
    };
    let _ = upstream.set_nodelay(true);
    let (upstream_read, upstream_write) = upstream.split();
    let (input, output) = session.counters(&rt.metrics);
    let mut upstream_write = MeasuredWriter::new(upstream_write, input);
    if !wire.is_empty() {
        // Reuse the same writer for the pre-read prefix and subsequent bytes.
        // A timeout after a short write must retain the bytes already accepted.
        tokio::select! {
            biased;
            _ = rt.cancel.cancelled() => return Err(499),
            result = timeout(idle, upstream_write.write_all(&wire)) => {
                result.map_err(|_| 408u16)?.map_err(|_| 502u16)?;
            }
        }
    }
    drop(wire);
    let (client_read, client_write) = socket.split();
    let transfer = relay(
        client_read,
        upstream_write,
        upstream_read,
        MeasuredWriter::new(client_write, output),
        idle,
    );
    tokio::pin!(transfer);
    // The transfer owns any partially written bytes and both FIN states.
    // Keep polling the same future after a stop. A clean close can finish
    // early, and activity may reset the idle timer but never the deadline.
    let result = tokio::select! {
        biased;
        _ = rt.cancel.cancelled() => {
            let Some(deadline) = rt.tcp_deadline().filter(|at| *at > Instant::now()) else {
                return Err(499);
            };
            tokio::select! {
                biased;
                _ = tokio::time::sleep_until(deadline) => return Err(499),
                result = &mut transfer => result,
            }
        }
        result = &mut transfer => result,
    };
    result.map_err(|e| {
        if e.kind() == io::ErrorKind::TimedOut {
            408
        } else {
            502
        }
    })
}

async fn open(
    rt: &Runtime,
    listener: &Listener,
    socket: &mut TcpStream,
    peer: SocketAddr,
    session: &mut Session,
) -> Result<(TcpStream, Duration, Vec<u8>), u16> {
    let (host, wire) = if listener.protocol == "tls" {
        match timeout(Duration::from_secs(5), hello::read(socket)).await {
            Ok(Ok(hello)) => hello,
            Ok(Err(_)) => return Err(400),
            Err(_) => return Err(408),
        }
    } else {
        (String::new(), Vec::new())
    };
    let (upstream, idle) = session
        .connect(rt, listener, &host, peer, |addresses| async move {
            TcpStream::connect(addresses.as_slice()).await
        })
        .await?;
    Ok((upstream, idle, wire))
}

// Track progress in both directions with a single idle timer. Buffers live on
// the heap to keep the async state small during the accept/handshake stage.
async fn relay(
    client_read: impl AsyncRead + Unpin,
    upstream_write: impl AsyncWrite + Unpin,
    upstream_read: impl AsyncRead + Unpin,
    client_write: impl AsyncWrite + Unpin,
    idle: Duration,
) -> io::Result<()> {
    let progress = Progress::new();
    let transfers = async {
        tokio::try_join!(
            transfer(client_read, upstream_write, &progress),
            transfer(upstream_read, client_write, &progress),
        )?;
        Ok(())
    };
    tokio::select! {
        result = transfers => result,
        _ = progress.expired(idle) => Err(io::ErrorKind::TimedOut.into())
    }
}

struct Progress {
    start: Instant,
    last_ns: AtomicU64,
}
impl Progress {
    fn new() -> Self {
        Self {
            start: Instant::now(),
            last_ns: AtomicU64::new(0),
        }
    }
    fn advance(&self) {
        self.last_ns
            .store(self.start.elapsed().as_nanos() as u64, Relaxed);
    }
    async fn expired(&self, idle: Duration) {
        let mut wait = idle;
        loop {
            sleep(wait).await;
            let last = Duration::from_nanos(self.last_ns.load(Relaxed));
            let age = self.start.elapsed().saturating_sub(last);
            if age >= idle {
                return;
            }
            wait = idle - age;
        }
    }
}

async fn transfer(
    mut read: impl AsyncRead + Unpin,
    mut write: impl AsyncWrite + Unpin,
    progress: &Progress,
) -> io::Result<()> {
    let mut buf = vec![0; 8192];
    loop {
        let n = read.read(&mut buf).await?;
        if n == 0 {
            // Propagate FIN in this direction only. A server can still send
            // its response after the downstream client closes its write half.
            return write.shutdown().await;
        }
        let mut sent = 0;
        while sent < n {
            let written = write.write(&buf[sent..n]).await?;
            if written == 0 {
                return Err(io::ErrorKind::WriteZero.into());
            }
            progress.advance();
            sent += written;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{duplex, split};
    #[tokio::test]
    async fn fin_still_permits_upstream_response() {
        let (mut client, down) = duplex(4);
        let (up, mut server) = duplex(4);
        let mut stats = Session::default();
        let metrics = Metrics::new();
        let (input, output) = stats.counters(&metrics);
        let (cr, cw) = split(down);
        let (ur, uw) = split(up);
        let (done, (), ()) = tokio::join!(
            relay(
                cr,
                MeasuredWriter::new(uw, input),
                ur,
                MeasuredWriter::new(cw, output),
                Duration::from_secs(1)
            ),
            async {
                client.write_all(b"request").await.unwrap();
                client.shutdown().await.unwrap();
                let mut response = Vec::new();
                client.read_to_end(&mut response).await.unwrap();
                assert_eq!(response, b"received");
            },
            async {
                let mut request = Vec::new();
                server.read_to_end(&mut request).await.unwrap();
                assert_eq!(request, b"request");
                server.write_all(b"received").await.unwrap();
                server.shutdown().await.unwrap();
            }
        );
        done.unwrap();
        assert_eq!((stats.bytes_in, stats.bytes_out), (7, 8));
        let live = metrics.snapshot();
        assert_eq!(live["bytesIn"], 7);
        assert_eq!(live["bytesOut"], 8);
        assert_eq!(live["requests"], 0);
    }

    #[tokio::test]
    async fn stalled_streams_time_out() {
        let (_client, down) = duplex(4);
        let (up, _server) = duplex(4);
        let (cr, cw) = split(down);
        let (ur, uw) = split(up);
        let err = relay(cr, uw, ur, cw, Duration::from_millis(10))
            .await
            .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }

    #[tokio::test]
    async fn timed_out_prefix_retains_only_the_successful_short_write() {
        let (upstream, _stalled) = duplex(3);
        let metrics = Metrics::new();
        let mut session = Session {
            route: "sni".into(),
            service: "origin".into(),
            revision: 29,
            ..Session::default()
        };
        let start = Instant::now();
        {
            let (input, _output) = session.counters(&metrics);
            let mut writer = MeasuredWriter::new(upstream, input);
            let result = timeout(Duration::from_millis(10), writer.write_all(b"prefix")).await;
            assert!(result.is_err());
        }
        assert_eq!(metrics.snapshot()["bytesIn"], 3);
        session.record(&metrics, "TLS", 408, start);
        let view = metrics.snapshot();
        assert_eq!(view["requests"], 1);
        assert_eq!(view["bytesIn"], 3);
        assert_eq!(view["bytesOut"], 0);
        assert_eq!(view["services"][0]["bytesIn"], 3);
        assert_eq!(view["routes"][0]["bytesIn"], 3);
        assert_eq!(view["logs"][0]["revision"], 29);
    }

    #[tokio::test]
    async fn cancelled_relay_counts_written_bytes_not_buffered_reads() {
        let (mut client, down) = duplex(2);
        let (up, mut server) = duplex(3);
        // Fill both read buffers. Each copy can write at most the opposite
        // buffer size. The unread byte in flight must never be reported.
        client.write_all(b"hi").await.unwrap();
        server.write_all(b"abc").await.unwrap();
        let (cr, cw) = split(down);
        let (ur, uw) = split(up);
        let mut session = Session::default();
        let metrics = Metrics::new();
        {
            let (input, output) = session.counters(&metrics);
            let forward = relay(
                cr,
                MeasuredWriter::new(uw, input),
                ur,
                MeasuredWriter::new(cw, output),
                Duration::from_secs(1),
            );
            tokio::pin!(forward);
            assert!(futures_util::poll!(&mut forward).is_pending());
            let live = metrics.snapshot();
            assert_eq!(live["bytesIn"], 2);
            assert_eq!(live["bytesOut"], 2);
            assert_eq!(live["requests"], 0);
        }
        assert_eq!((session.bytes_in, session.bytes_out), (2, 2));
    }
}
