use super::*;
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
    let passthrough = listener.protocol == "tls";
    let status = tokio::select! {
        _ = rt.cancel.cancelled() => 499,
        result = forward(&rt, &listener, &mut socket, peer, &mut session) => {
            result.map_or_else(|status| status, |()| 200)
        }
    };
    session.record(&rt, if passthrough { "TLS" } else { "TCP" }, status, start);
}

async fn forward(
    rt: &Runtime,
    listener: &Listener,
    socket: &mut TcpStream,
    peer: SocketAddr,
    session: &mut Session,
) -> Result<(), u16> {
    let (host, wire) = if listener.protocol == "tls" {
        match timeout(Duration::from_secs(5), hello::read(socket)).await {
            Ok(Ok(hello)) => hello,
            Ok(Err(_)) => return Err(400),
            Err(_) => return Err(408),
        }
    } else {
        (String::new(), Vec::new())
    };
    let (mut upstream, idle) = session
        .connect(rt, listener, &host, peer, |addresses| async move {
            TcpStream::connect(addresses.as_slice()).await
        })
        .await?;
    let _ = upstream.set_nodelay(true);
    if !wire.is_empty() {
        timeout(idle, upstream.write_all(&wire))
            .await
            .map_err(|_| 408u16)?
            .map_err(|_| 502u16)?;
        session.bytes_in += wire.len() as u64;
    }
    drop(wire);
    let (client_read, client_write) = socket.split();
    let (upstream_read, upstream_write) = upstream.split();
    relay(
        client_read,
        upstream_write,
        upstream_read,
        client_write,
        idle,
        session,
    )
    .await
    .map_err(|e| {
        if e.kind() == io::ErrorKind::TimedOut {
            408
        } else {
            502
        }
    })
}

// Track progress in both directions with a single idle timer. Buffers live on
// the heap to keep the async state small during the accept/handshake stage.
async fn relay(
    client_read: impl AsyncRead + Unpin,
    upstream_write: impl AsyncWrite + Unpin,
    upstream_read: impl AsyncRead + Unpin,
    client_write: impl AsyncWrite + Unpin,
    idle: Duration,
    session: &mut Session,
) -> io::Result<()> {
    let progress = Progress::new();
    let transfers = async {
        tokio::try_join!(
            transfer(
                client_read,
                upstream_write,
                &progress,
                &mut session.bytes_in
            ),
            transfer(
                upstream_read,
                client_write,
                &progress,
                &mut session.bytes_out
            ),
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
    count: &mut u64,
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
            *count += written as u64;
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
        let (cr, cw) = split(down);
        let (ur, uw) = split(up);
        let (done, (), ()) = tokio::join!(
            relay(cr, uw, ur, cw, Duration::from_secs(1), &mut stats),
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
    }

    #[tokio::test]
    async fn stalled_streams_time_out() {
        let (_client, down) = duplex(4);
        let (up, _server) = duplex(4);
        let (cr, cw) = split(down);
        let (ur, uw) = split(up);
        let err = relay(
            cr,
            uw,
            ur,
            cw,
            Duration::from_millis(10),
            &mut Session::default(),
        )
        .await
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::TimedOut);
    }
}
