use super::*;
use http_body_util::BodyExt;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    time::timeout,
};

const LIMIT: Duration = Duration::from_secs(4);

async fn read_head(peer: &mut TcpStream, path: &str) {
    let mut buf = [0; 256];
    let mut n = 0;
    while !buf[..n].ends_with(b"\r\n\r\n") {
        let used = peer.read(&mut buf[n..]).await.unwrap();
        assert_ne!(used, 0);
        n += used;
    }
    assert!(buf[..n].starts_with(format!("GET {path} HTTP/1.1\r\n").as_bytes()));
}

// Withhold the terminating chunk so the download must drive the socket.
// Drop the listener to make a second dial fail rather than hide lost reuse.
async fn partial() -> (Arc<Pool>, TcpStream, Body) {
    let origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let pool = Arc::new(Pool::new(
        HttpConnector::new_with_resolver(Resolver::default()),
        format!("http://{}/", origin.local_addr().unwrap())
            .parse()
            .unwrap(),
        HeaderValue::from_static("origin.test"),
        1,
        None,
    ));
    let request = Request::get("/first").body(Body::empty()).unwrap();
    let (reply, peer) = tokio::join!(pool.request(request), async {
        let mut peer = origin.accept().await.unwrap().0;
        read_head(&mut peer, "/first").await;
        peer.write_all(
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nTrailer: X-End\r\n\r\n1\r\na\r\n",
        )
        .await
        .unwrap();
        peer
    });
    let mut body = reply.unwrap().into_body();
    let first = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert_eq!(first, "a");
    assert!(!body.is_end_stream());
    assert!(pool.idle().is_empty());
    (pool, peer, body)
}

async fn completed(trailers: bool) {
    let (pool, mut peer, mut body) = partial().await;
    if trailers {
        peer.write_all(b"0\r\nX-End: yes\r\n\r\n").await.unwrap();
        let fields = body
            .frame()
            .await
            .unwrap()
            .unwrap()
            .into_trailers()
            .unwrap();
        assert_eq!(fields["x-end"], "yes");
        // Mimic Hyper's writer, which consumes trailers and stops polling.
    } else {
        peer.write_all(b"0\r\n\r\n").await.unwrap();
        assert!(body.frame().await.is_none());
    }
    assert!(body.is_end_stream());
    drop(body);
    assert_eq!(pool.idle().len(), 1);
    let request = Request::get("/second").body(Body::empty()).unwrap();
    let (reply, ()) = tokio::join!(pool.request(request), async {
        read_head(&mut peer, "/second").await;
        peer.write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
            .await
            .unwrap();
    });
    assert_eq!(reply.unwrap().status(), 204);
}

#[tokio::test]
async fn valid_terminator_reuses_the_same_socket() {
    timeout(LIMIT, completed(false)).await.unwrap();
}

#[tokio::test]
async fn terminal_trailers_allow_reuse_without_an_extra_poll() {
    timeout(LIMIT, completed(true)).await.unwrap();
}

#[tokio::test]
async fn cancelling_before_the_terminator_closes_the_socket() {
    timeout(LIMIT, async {
        let (pool, mut peer, body) = partial().await;
        drop(body);
        assert!(pool.idle().is_empty());
        assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn malformed_or_truncated_chunks_do_not_enter_the_idle_pool() {
    timeout(LIMIT, async {
        for tail in [b"2\r\nb".as_slice(), b"Z\r\n", b"0\r\nbroken\r\n\r\n"] {
            let (pool, mut peer, body) = partial().await;
            peer.write_all(tail).await.unwrap();
            peer.shutdown().await.unwrap();
            assert!(body.collect().await.is_err());
            assert!(pool.idle().is_empty());
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn clean_completion_after_eviction_does_not_pin_the_old_pool() {
    timeout(LIMIT, async {
        let (pool, mut peer, mut body) = partial().await;
        let weak = Arc::downgrade(&pool);
        drop(pool);
        assert!(weak.upgrade().is_none());
        peer.write_all(b"0\r\n\r\n").await.unwrap();
        assert!(body.frame().await.is_none());
        drop(body);
        assert_eq!(peer.read(&mut [0]).await.unwrap(), 0);
    })
    .await
    .unwrap();
}
