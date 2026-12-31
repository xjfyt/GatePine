use super::*;
use std::os::unix::fs::PermissionsExt;
use uuid::Uuid;

struct Handler;

impl Plugin for Handler {
    async fn authorize(&self, request: &Authorize) -> io::Result<Decision> {
        match request.method.as_str() {
            "GET" => Ok(Decision::Allow),
            "POST" => Ok(Decision::Unauthorized),
            "PUT" => Ok(Decision::Forbidden),
            "DELETE" => Ok(Decision::Limited),
            _ => Err(io::ErrorKind::TimedOut.into()),
        }
    }

    async fn finish(&self, report: Finish) -> io::Result<()> {
        if report.consumer.is_some() {
            Ok(())
        } else {
            Err(io::ErrorKind::InvalidData.into())
        }
    }
}

fn auth(method: &str) -> Authorize {
    Authorize {
        version: VERSION,
        request_id: Uuid::new_v4(),
        revision: 1,
        policy: "external".into(),
        route: "site".into(),
        method: method.into(),
        consumer_policy: None,
        consumer: None,
        bearer: None,
        report: false,
    }
}

async fn query(mut client: UnixStream, request: &Request) -> io::Result<Reply> {
    write_frame(&mut client, request).await?;
    read_frame(&mut client).await
}

async fn rpc(request: Request) -> io::Result<Reply> {
    let (client, server) = UnixStream::pair()?;
    let (handled, result) = tokio::join!(exchange(server, &Handler), query(client, &request));
    assert_eq!(handled.is_ok(), result.is_ok());
    if let Ok(reply) = &result {
        assert_eq!(reply.version, VERSION);
        assert_eq!(reply.request_id, request.request_id());
    }
    result
}

#[tokio::test]
async fn correlates_decisions_and_rejects_protocol_or_handler_errors() {
    for (method, expected) in [
        ("GET", Action::Allow),
        ("POST", Action::Unauthorized),
        ("PUT", Action::Forbidden),
        ("DELETE", Action::Limited),
    ] {
        assert_eq!(
            rpc(Request::Authorize(auth(method))).await.unwrap().action,
            expected
        );
    }
    let mut wrong = auth("GET");
    wrong.version += 1;
    assert!(rpc(Request::Authorize(wrong)).await.is_err());
    let mut missing = auth("GET");
    missing.request_id = Uuid::nil();
    assert!(rpc(Request::Authorize(missing)).await.is_err());
    assert!(rpc(Request::Authorize(auth("OPTIONS"))).await.is_err());
}

#[tokio::test]
async fn only_successful_finish_receives_an_ack() {
    for consumer in [None, Some("desk".to_owned())] {
        let known = consumer.is_some();
        let request = Request::Finish(Finish {
            version: VERSION,
            request_id: Uuid::new_v4(),
            revision: 1,
            policy: "external".into(),
            route: "site".into(),
            consumer_policy: consumer.as_ref().map(|_| "keys".into()),
            consumer,
            status: 499,
            bytes_in: 0,
            bytes_out: 1024,
            usage: None,
        });
        let response = rpc(request).await;
        if known {
            assert_eq!(response.unwrap().action, Action::Ack);
        } else {
            assert!(response.is_err());
        }
    }
}

#[tokio::test]
async fn binds_privately_and_only_removes_its_own_socket() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("demo.sock");
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o750)).unwrap();
    assert!(serve(&path, Handler, async {}).await.is_err());
    assert!(!path.exists());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let shutdown = async {
        let stream = UnixStream::connect(&path).await.unwrap();
        let reply = query(stream, &Request::Authorize(auth("GET")))
            .await
            .unwrap();
        assert_eq!(reply.action, Action::Allow);
    };
    timeout(DEADLINE, serve(&path, Handler, shutdown))
        .await
        .unwrap()
        .unwrap();
    assert!(!path.exists());
    serve(&path, Handler, async {
        fs::remove_file(&path).unwrap();
        fs::write(&path, b"replacement").unwrap();
    })
    .await
    .unwrap();
    assert!(serve(&path, Handler, async {}).await.is_err());
    assert_eq!(fs::read(&path).unwrap(), b"replacement");
}

#[tokio::test]
async fn describe_is_opt_in_and_rejects_another_version() {
    let (mut client, server) = UnixStream::pair().unwrap();
    write_frame(&mut client, &Incoming::Describe { version: VERSION })
        .await
        .unwrap();
    let err = exchange(server, &Handler).await.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::Unsupported);
    assert!(read_frame::<Description>(&mut client).await.is_err());

    let (mut client, server) = UnixStream::pair().unwrap();
    write_frame(
        &mut client,
        &Incoming::Describe {
            version: VERSION + 1,
        },
    )
    .await
    .unwrap();
    let err = exchange(server, &Handler).await.unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(read_frame::<Description>(&mut client).await.is_err());
}

#[tokio::test]
async fn inspection_never_enters_either_handler_and_normal_calls_still_work() {
    use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};
    struct Demo(Arc<AtomicUsize>);

    impl Plugin for Demo {
        const CAPABILITIES: Option<Capabilities> = Some(Capabilities {
            credential: Credential::None,
            requires_consumer: false,
            report: ReportMode::Optional,
        });

        async fn authorize(&self, _: &Authorize) -> io::Result<Decision> {
            self.0.fetch_add(1, Relaxed);
            Ok(Decision::Allow)
        }

        async fn finish(&self, _: Finish) -> io::Result<()> {
            self.0.fetch_add(1, Relaxed);
            Ok(())
        }
    }

    let calls = Arc::new(AtomicUsize::new(0));
    let dir = tempfile::tempdir().unwrap();
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let path = dir.path().join("test.sock");
    serve(&path, Demo(calls.clone()), async {
        let reply = describe(&path).await.unwrap();
        assert_eq!(reply.version, VERSION);
        assert_eq!(reply.max_frame_bytes, MAX_FRAME);
        assert_eq!(reply.max_concurrent, CONCURRENCY);
        assert_eq!(reply.deadline_ms, DEADLINE.as_millis() as u64);
        assert_eq!(Some(reply.capabilities), Demo::CAPABILITIES);
        assert_eq!(calls.load(Relaxed), 0);
        let client = UnixStream::connect(&path).await.unwrap();
        let reply = query(client, &Request::Authorize(auth("GET")))
            .await
            .unwrap();
        assert_eq!(reply.action, Action::Allow);
        describe(&path).await.unwrap();
        assert_eq!(calls.load(Relaxed), 1);
    })
    .await
    .unwrap();
}
