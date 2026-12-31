use super::*;
use crate::workers::Workers;
use std::sync::Weak;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpStream,
    time::timeout,
};

async fn headers(socket: &mut BufReader<TcpStream>) -> Result<String> {
    let mut text = String::new();
    while !text.ends_with("\r\n\r\n") {
        ensure!(socket.read_line(&mut text).await? > 0, "unexpected EOF");
    }
    Ok(text)
}

#[tokio::test]
async fn old_snapshots_retire_before_body_completion_and_on_cancellation() -> Result<()> {
    // Hand the already-bound socket to the first activation. Subsequent
    // publications reuse it, so there is no free-port discovery race.
    let ingress = TcpListener::bind("127.0.0.1:0").await?;
    let addr = ingress.local_addr()?;
    let origin = TcpListener::bind("127.0.0.1:0").await?;
    let mut cfg: Config = serde_json::from_value(serde_json::json!({
        "listeners":[{"id":"web","protocol":"http","bind":"127.0.0.1","port":addr.port()}],
        "services":[{"id":"app","protocol":"http","endpoints":[
            {"host":"127.0.0.1","port":origin.local_addr()?.port()}]}],
        "routes":[{"id":"home","listenerId":"web","host":"app.test","pathPrefix":"/",
            "action":"proxy","serviceId":"app","policyIds":["mark"]}],
        "policies":[{"id":"mark","responseHeaders":{"x-revision":"1"}}]
    }))?;
    let data = tempfile::tempdir()?;
    let history = Arc::new(History::open(&data.path().join("gateway.db"))?);
    let (_guard, workers) = Workers::start(1)?;
    let rt = Runtime::new(data.path(), history, 16, workers, 9080)?;
    let prepared = Prepared {
        tls: validate(&cfg, &rt.sites, &rt.certs)?,
        sockets: vec![(cfg.listeners[0].clone(), Socket::Tcp(ingress))],
        config: Arc::new(cfg.clone()),
    };
    let first = rt
        .history
        .commit_operation(0, &cfg, "test", "initial", None)?;
    rt.activate(first, prepared, &mut *rt.bound.lock().await);

    timeout(Duration::from_secs(10), async {
        let mut requests = Vec::new();
        for revision in 1..=4 {
            let snapshot: Weak<Snapshot> = Arc::downgrade(&rt.snapshot());
            let mut client = TcpStream::connect(addr).await?;
            client
                .write_all(b"GET / HTTP/1.1\r\nHost: app.test\r\n\r\n")
                .await?;
            let mut upstream = BufReader::new(origin.accept().await?.0);
            // A real upstream request is the barrier. Keep its first byte
            // pending across the swap without relying on scheduler timing.
            assert!(headers(&mut upstream).await?.starts_with("GET / HTTP/1.1"));
            requests.push((
                revision,
                snapshot,
                BufReader::new(client),
                upstream.into_inner(),
            ));
            cfg.policies[0]
                .response_headers
                .insert("x-revision".into(), (revision + 1).to_string());
            rt.publish(
                revision,
                Candidate::New(Box::new(cfg.clone())),
                "test".into(),
                "rotate".into(),
                None,
            )
            .await?;
        }

        let mut bodies = Vec::new();
        let mut cancelled = Vec::new();
        for (revision, snapshot, mut client, mut upstream) in requests {
            if revision % 2 == 0 {
                drop(client);
                // Keep the origin open to ensure that cancellation alone
                // releases the pending request and its snapshot.
                cancelled.push((snapshot, upstream));
                continue;
            }
            upstream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\na")
                .await?;
            let response = headers(&mut client).await?.to_ascii_lowercase();
            assert!(response.contains(&format!("\r\nx-revision: {revision}\r\n")));
            assert_eq!(client.read_u8().await?, b'a');
            assert!(
                snapshot.upgrade().is_none(),
                "body pinned revision {revision}"
            );
            bodies.push((client, upstream));
        }

        for (mut client, mut upstream) in bodies {
            upstream.write_all(b"b").await?;
            assert_eq!(client.read_u8().await?, b'b');
        }
        // Acquire all socket permits, including those of cancelled requests,
        // before inspecting their weak references.
        let _drained = rt.capacity.acquire_many(rt.limit as u32).await?;
        // The transport and the in-flight dispatch future can drop in either
        // order. Let the sole worker finish that poll before asserting.
        rt.workers.next().spawn(async {}).await?;
        for (snapshot, _upstream) in cancelled {
            assert!(
                snapshot.upgrade().is_none(),
                "cancelled request retained a snapshot"
            );
        }
        rt.shutdown(0).await;
        let first = rt.tcp_deadline().expect("shutdown deadline");
        assert!(first <= tokio::time::Instant::now());
        rt.shutdown(DRAIN_SECONDS).await;
        assert_eq!(rt.tcp_deadline(), Some(first));
        Ok(())
    })
    .await
    .context("snapshot lifecycle test timed out")?
}

#[test]
fn udp_wildcard_notice_does_not_block_unrelated_renewals() {
    let cfg = Config {
        listeners: vec![Listener {
            id: "udp".into(),
            protocol: "udp".into(),
            bind: "0.0.0.0".into(),
            port: 9123,
            ..Default::default()
        }],
        ..Default::default()
    };
    assert!(
        diff(&Config::default(), &cfg)
            .warnings
            .iter()
            .any(|w| w.contains("通配"))
    );
    let mut next = cfg.clone();
    next.certificates.push(crate::model::Certificate {
        id: "example".into(),
        ..Default::default()
    });
    assert!(diff(&cfg, &next).warnings.is_empty());
}
