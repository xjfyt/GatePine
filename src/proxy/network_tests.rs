//! One-shot loopback peers. Use real TCP rather than intercepting the HTTP client.
use super::*;
use axum::http::{HeaderMap, HeaderValue};
use http_body_util::{BodyExt, Full};
use hyper::{
    body::{Bytes, Incoming},
    server::conn::{http1, http2},
    service::service_fn,
};
use hyper_util::rt::TokioExecutor;
use std::{convert::Infallible, io::ErrorKind, sync::Arc};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
    time::timeout,
};

const BUDGET: Duration = Duration::from_secs(8);

async fn listen() -> (TcpListener, Endpoint) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    (
        listener,
        Endpoint {
            host: "127.0.0.1".into(),
            port,
            ..Endpoint::default()
        },
    )
}

fn service(protocol: &str) -> Service {
    Service {
        protocol: protocol.into(),
        ..Service::default()
    }
}

async fn read_head(stream: &mut TcpStream) -> String {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 8192);
        bytes.push(stream.read_u8().await.unwrap());
    }
    String::from_utf8(bytes).unwrap().to_ascii_lowercase()
}

#[tokio::test]
async fn websocket_upgrade_bridges_both_directions_and_releases_on_disconnect() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        let (gateway, _) = listen().await;
        let addr = gateway.local_addr().unwrap();

        // A masked "ok" from the browser, an unmasked "hi" from the server.
        const HI: [u8; 4] = [0x81, 2, b'h', b'i'];
        const OK: [u8; 8] = [0x81, 0x82, 1, 2, 3, 4, b'o' ^ 1, b'k' ^ 2];
        let (received, ack) = tokio::sync::oneshot::channel();
        let (close, wait) = tokio::sync::oneshot::channel();
        let origin = tokio::spawn(async move {
            let (mut stream, _) = origin.accept().await.unwrap();
            let head = read_head(&mut stream).await;
            assert!(head.starts_with("get /channel?a=1 http/1.1"));
            assert!(head.contains("upgrade: websocket\r\n"));
            assert!(head.contains("sec-websocket-version: 13\r\n"));
            let message = concat!(
                "HTTP/1.1 101 Switching Protocols\r\n",
                "Connection: Upgrade\r\n",
                "Upgrade: websocket\r\n",
                "Sec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n",
                "\r\n",
            );
            stream.write_all(message.as_bytes()).await.unwrap();
            stream.write_all(&HI).await.unwrap();
            let mut reply = [0; 8];
            stream.read_exact(&mut reply).await.unwrap();
            assert_eq!(reply, OK);
            received.send(()).unwrap();
            // An unresponsive peer must not hold a service slot indefinitely
            // after the browser's transport disappears.
            wait.await.unwrap();
        });

        let pool = Arc::new(Pool::new());
        let http = Service {
            id: "chat".into(),
            endpoints: vec![endpoint],
            max_in_flight: 1,
            ..service("http")
        };
        let config = crate::model::Config {
            services: vec![http.clone()],
            ..Default::default()
        };
        pool.reconcile(&config);
        let proxy_pool = pool.clone();
        let gateway = tokio::spawn(async move {
            let (stream, peer) = gateway.accept().await.unwrap();
            let client = Client::new().unwrap();
            let proxy = service_fn(|request: Request<Incoming>| async {
                let (response, _) = forward(
                    &client,
                    &proxy_pool,
                    &CancellationToken::new(),
                    crate::pool::Backend {
                        service: &http,
                        group: None,
                    },
                    request.map(Body::new),
                    peer,
                    false,
                )
                .await;
                Ok::<_, Infallible>(response)
            });
            http1::Builder::new()
                .serve_connection(TokioIo::new(stream), proxy)
                .with_upgrades()
                .await
                .unwrap();
        });

        let mut browser = TcpStream::connect(addr).await.unwrap();
        let message = concat!(
            "GET /channel?a=1 HTTP/1.1\r\n",
            "Host: chat.example\r\n",
            "Connection: keep-alive, Upgrade\r\n",
            "Upgrade: websocket\r\n",
            "Sec-WebSocket-Version: 13\r\n",
            "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n",
            "\r\n",
        );
        browser.write_all(message.as_bytes()).await.unwrap();
        let head = read_head(&mut browser).await;
        assert!(head.starts_with("http/1.1 101 "));
        assert!(head.contains("sec-websocket-accept: "));
        let mut greeting = [0; 4];
        browser.read_exact(&mut greeting).await.unwrap();
        assert_eq!(greeting, HI);
        browser.write_all(&OK).await.unwrap();
        ack.await.unwrap();
        assert_eq!(pool.service_limits(&config)[0]["inFlight"], 1);
        drop(browser);
        while pool.service_limits(&config)[0]["inFlight"] != 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        close.send(()).unwrap();
        origin.await.unwrap();
        gateway.await.unwrap();
    })
    .await
    .expect("WebSocket relay stalled");
}

#[tokio::test]
async fn events_arrive_before_eof_and_cancellation_releases_origin() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        let upstream = tokio::spawn(async move {
            let (mut stream, _) = origin.accept().await.unwrap();
            let head = read_head(&mut stream).await;
            assert!(head.starts_with("get /events?after=3 http/1.1"));
            assert!(head.contains("x-forwarded-for: 127.0.0.1\r\n"));
            assert!(head.contains("x-forwarded-proto: https\r\n"));
            // Never send the final chunk. A buffering proxy will deadlock here.
            let message = concat!(
                "HTTP/1.1 200 OK\r\n",
                "Content-Type: text/event-stream\r\n",
                "Transfer-Encoding: chunked\r\n",
                "\r\n",
                "9\r\n",
                "data: 4\n\n\r\n",
            );
            stream.write_all(message.as_bytes()).await.unwrap();
            // No heartbeat. The client dropping a quiet stream must still
            // close its upstream without waiting for another server write.
            let err = stream.read_u8().await.unwrap_err();
            assert!(matches!(
                err.kind(),
                ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
            ));
        });
        let client = Client::new().unwrap();
        let request = http::Request::get("/events?after=3")
            .header(HOST, "events.example")
            .header("x-forwarded-for", "192.0.2.2")
            .body(Body::empty())
            .unwrap();
        let mut response = exchange(
            &client,
            &CancellationToken::new(),
            &service("http"),
            &endpoint,
            request,
            "127.0.0.1:5000".parse().unwrap(),
            true,
            &mut None,
        )
        .await
        .unwrap();
        assert_eq!(response.headers()["content-type"], "text/event-stream");
        let mut received = Vec::new();
        while received.len() < 9 {
            let frame = response.body_mut().frame().await.unwrap().unwrap();
            received.extend_from_slice(frame.data_ref().unwrap());
        }
        assert_eq!(received, b"data: 4\n\n");
        drop(response);
        upstream.await.unwrap();
        drop(client);
    })
    .await
    .expect("SSE first event or upstream cancellation stalled");
}

const GRPC: &[u8] = b"\x00\x00\x00\x00\x02ok";

async fn grpc_origin(request: Request<Incoming>) -> Result<Response, Infallible> {
    assert_eq!(request.version(), Version::HTTP_2);
    assert_eq!(request.headers()["te"], "trailers");
    assert_eq!(request.headers()["x-forwarded-host"], "public.example");
    if request.uri().scheme_str() == Some("https") {
        assert_eq!(request.uri().host(), Some("public.example"));
    }
    assert_eq!(request.uri().path(), "/echo.Service/Call");
    assert_eq!(
        request.into_body().collect().await.unwrap().to_bytes(),
        GRPC
    );
    let body = Full::new(Bytes::from_static(GRPC)).with_trailers(async {
        let mut trailers = HeaderMap::new();
        trailers.insert("grpc-status", HeaderValue::from_static("0"));
        Some(Ok(trailers))
    });
    Ok(http::Response::builder()
        .header("content-type", "application/grpc")
        .body(Body::new(body))
        .unwrap())
}

async fn assert_grpc(client: &Client, service: Service, endpoint: Endpoint) {
    let request = http::Request::post("/echo.Service/Call")
        .version(Version::HTTP_2)
        .header(HOST, "public.example")
        .header("content-type", "application/grpc")
        .header("te", "trailers")
        .body(Body::from(GRPC))
        .unwrap();
    let response = exchange(
        client,
        &CancellationToken::new(),
        &service,
        &endpoint,
        request,
        "127.0.0.1:5000".parse().unwrap(),
        true,
        &mut None,
    )
    .await
    .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let body = response.into_body().collect().await.unwrap();
    assert_eq!(body.trailers().unwrap()["grpc-status"], "0");
    assert_eq!(body.to_bytes(), GRPC);
}

#[tokio::test]
async fn h2c_forwards_grpc_status_trailers() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        tokio::spawn(async move {
            let (stream, _) = origin.accept().await.unwrap();
            http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(stream), service_fn(grpc_origin))
                .await
                .unwrap();
        });
        assert_grpc(&Client::new().unwrap(), service("h2c"), endpoint).await;
    })
    .await
    .expect("H2C exchange stalled");
}

#[tokio::test]
async fn tls_dials_endpoint_with_configured_sni_and_negotiates_h2() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        let hostname = "grpc.internal.example";
        let pair = rcgen::generate_simple_self_signed(vec![hostname.into()]).unwrap();
        let anchor = tempfile::NamedTempFile::new().unwrap();
        std::fs::write(anchor.path(), pair.cert.pem()).unwrap();
        let client = Client::with_roots(Default::default(), Some(anchor.path())).unwrap();
        let key = rustls::pki_types::PrivatePkcs8KeyDer::from(pair.signing_key.serialize_der());
        let mut config = rustls::ServerConfig::builder_with_provider(crate::tls::provider())
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![pair.cert.der().clone()], key.into())
            .unwrap();
        config.alpn_protocols = vec![b"h2".to_vec()];
        let accept = tokio_rustls::TlsAcceptor::from(Arc::new(config));
        tokio::spawn(async move {
            let (stream, _) = origin.accept().await.unwrap();
            let tls = accept.accept(stream).await.unwrap();
            assert_eq!(tls.get_ref().1.server_name(), Some(hostname));
            assert_eq!(tls.get_ref().1.alpn_protocol(), Some(&b"h2"[..]));
            http2::Builder::new(TokioExecutor::new())
                .serve_connection(TokioIo::new(tls), service_fn(grpc_origin))
                .await
                .unwrap();
        });
        let mut upstream = service("https");
        upstream.server_name = hostname.into();
        upstream.preserve_host = true;
        assert_grpc(&client, upstream, endpoint).await;
    })
    .await
    .expect("TLS + H2 exchange stalled");
}

#[tokio::test]
async fn http1_reuses_one_origin_connection_and_obeys_close() {
    timeout(BUDGET, async {
        let (listener, endpoint) = listen().await;
        let origin = tokio::spawn(async move {
            for i in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                for j in 0..3 {
                    let request = read_head(&mut stream).await;
                    assert!(request.starts_with("get /path?x=1 http/1.1\r\n"));
                    assert!(request.contains("host: app.example\r\n"));
                    assert!(request.contains("x-forwarded-host: app.example:80\r\n"));
                    let connection = if j == 2 { "close" } else { "keep-alive" };
                    let response = format!(
                        "HTTP/1.1 200 OK\r\nConnection: {connection}\r\nContent-Length: 2\r\n\r\n{i}{j}"
                    );
                    stream.write_all(response.as_bytes()).await.unwrap();
                }
            }
        });
        let client = Client::new().unwrap();
        let mut upstream = service("http");
        upstream.preserve_host = true;
        for i in 0..2 {
            for j in 0..3 {
                let request = http::Request::get("http://app.example:80/path?x=1")
                    .body(Body::empty())
                    .unwrap();
                let response = exchange(
                    &client,
                    &CancellationToken::new(),
                    &upstream,
                    &endpoint,
                    request,
                    "127.0.0.1:5500".parse().unwrap(),
                    false,
                    &mut None,
                )
                .await.unwrap();
                assert!(!response.headers().contains_key("connection"));
                assert_eq!(response.into_body().collect().await.unwrap().to_bytes(), format!("{i}{j}"));
            }
        }
        origin.await.unwrap();
    }).await.expect("HTTP/1 keepalive did not reuse the expected origin");
}

#[tokio::test]
async fn http1_does_not_share_origin_connections_across_virtual_hosts() {
    timeout(BUDGET, async {
        let (listener, endpoint) = listen().await;
        let origin = tokio::spawn(async move {
            let mut open = Vec::new();
            for host in ["one.example", "two.example"] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let request = read_head(&mut stream).await;
                assert!(request.contains(&format!("\r\nhost: {host}\r\n")));
                stream
                    .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                    .await
                    .unwrap();
                open.push(stream);
            }
            // Both idle channels remain available independently.
            for mut stream in open {
                assert!(read_head(&mut stream).await.starts_with("get /again "));
                stream
                    .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                    .await
                    .unwrap();
            }
        });
        let client = Client::new().unwrap();
        let mut upstream = service("http");
        upstream.preserve_host = true;
        for uri in ["/", "/again"] {
            for host in ["one.example", "two.example"] {
                let request = http::Request::get(uri)
                    .header(HOST, host)
                    .body(Body::empty())
                    .unwrap();
                let response = exchange(
                    &client,
                    &CancellationToken::new(),
                    &upstream,
                    &endpoint,
                    request,
                    "127.0.0.1:5500".parse().unwrap(),
                    false,
                    &mut None,
                )
                .await
                .unwrap();
                assert_eq!(response.status(), StatusCode::NO_CONTENT);
            }
        }
        origin.await.unwrap();
    })
    .await
    .expect("virtual host changed the connection identity");
}

#[tokio::test]
async fn stale_idle_origin_is_discarded_before_a_write() {
    timeout(BUDGET, async {
        let (listener, endpoint) = listen().await;
        let (close, closed) = tokio::sync::oneshot::channel();
        let (done, complete) = tokio::sync::oneshot::channel();
        let origin = tokio::spawn(async move {
            let (mut first, _) = listener.accept().await.unwrap();
            assert!(read_head(&mut first).await.starts_with("get /first "));
            first
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
            closed.await.unwrap();
            first.shutdown().await.unwrap();
            done.send(()).unwrap();
            let (mut second, _) = listener.accept().await.unwrap();
            assert!(read_head(&mut second).await.starts_with("post /second "));
            second
                .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .await
                .unwrap();
            assert_eq!(
                first.read_u8().await.unwrap_err().kind(),
                ErrorKind::UnexpectedEof
            );
        });
        let client = Client::new().unwrap();
        let upstream = client
            .upstream(&service("http"), &endpoint, None, false)
            .unwrap();
        let first = Request::get("/first").body(Body::empty()).unwrap();
        let reply = upstream.request(first).await.unwrap();
        assert_eq!(reply.into_body().collect().await.unwrap().to_bytes(), "ok");
        close.send(()).unwrap();
        complete.await.unwrap();
        // Allow the runtime to deliver the FIN to the registered TCP resource.
        tokio::time::sleep(Duration::from_millis(20)).await;
        let second = Request::post("/second").body(Body::empty()).unwrap();
        assert_eq!(
            upstream.request(second).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        origin.await.unwrap();
    })
    .await
    .expect("closed idle socket was retained");
}

#[tokio::test]
async fn provider_posts_do_not_export_client_identity() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        let upstream = tokio::spawn(async move {
            let (mut stream, _) = origin.accept().await.unwrap();
            let head = read_head(&mut stream).await;
            assert!(head.starts_with("post /v1/messages http/1.1"));
            assert!(head.contains("content-type: application/json\r\n"));
            assert!(!head.contains("x-forwarded-"));
            assert!(!head.contains("x-real-ip"));
            stream
                .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                .await
                .unwrap();
        });
        let req = Request::post("/v1/messages")
            .extension(OriginOnly)
            .header("content-type", "application/json")
            .body(Body::empty())
            .unwrap();
        let response = exchange(
            &Client::new().unwrap(),
            &CancellationToken::new(),
            &service("http"),
            &endpoint,
            req,
            "192.0.2.10:5000".parse().unwrap(),
            true,
            &mut None,
        )
        .await
        .unwrap();
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        upstream.await.unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn http1_fragmented_downloads_reuse_only_completed_connections() {
    timeout(BUDGET, async {
        let (listener, endpoint) = listen().await;
        let origin = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            for index in 0..2 {
                let request = read_head(&mut stream).await;
                assert!(request.contains(&format!("x-real-ip: 192.0.2.{}\r\n", index + 1)));
                stream
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1048576\r\n\r\n")
                    .await
                    .unwrap();
                for _ in 0..(if index == 0 { 128 } else { 3 }) {
                    stream.write_all(&[42; 8192]).await.unwrap();
                    tokio::task::yield_now().await;
                }
            }
            stream.shutdown().await.unwrap();
            let (mut fresh, _) = listener.accept().await.unwrap();
            read_head(&mut fresh).await;
            fresh
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
        });
        let client = Client::new().unwrap();
        for n in 1..=3 {
            let req = Request::get("/download").body(Body::empty()).unwrap();
            let result = exchange(
                &client,
                &CancellationToken::new(),
                &service("http"),
                &endpoint,
                req,
                format!("192.0.2.{n}:4000").parse().unwrap(),
                false,
                &mut None,
            )
            .await
            .unwrap()
            .into_body()
            .collect()
            .await;
            match n {
                1 => assert_eq!(result.unwrap().to_bytes(), vec![42; 1_048_576]),
                2 => assert!(result.is_err()),
                _ => assert_eq!(result.unwrap().to_bytes(), "ok"),
            }
        }
        origin.await.unwrap();
    })
    .await
    .expect("fragmented download stalled");
}

#[tokio::test]
async fn keepalive_connections_are_reused_on_their_own_worker() {
    timeout(BUDGET, async {
        let (_owner, workers) = crate::workers::Workers::start(2).unwrap();
        let (listener, endpoint) = listen().await;
        let peer = tokio::spawn(async move {
            let mut clients = Vec::new();
            for n in 0..2 {
                let (mut stream, _) = listener.accept().await.unwrap();
                clients.push(tokio::spawn(async move {
                    for _ in 0..2 {
                        read_head(&mut stream).await;
                        let wire = format!("HTTP/1.1 200 OK\r\nContent-Length: 1\r\n\r\n{n}");
                        stream.write_all(wire.as_bytes()).await.unwrap();
                    }
                }));
            }
            for c in clients {
                c.await.unwrap();
            }
        });
        let client = Arc::new(Client::new().unwrap());
        for expected in ["0", "1", "0", "1"] {
            let client = client.clone();
            let ep = endpoint.clone();
            let response = workers
                .next()
                .spawn(async move {
                    let req = Request::get("/").body(Body::empty()).unwrap();
                    exchange(
                        &client,
                        &CancellationToken::new(),
                        &service("http"),
                        &ep,
                        req,
                        "127.0.0.1:5555".parse().unwrap(),
                        false,
                        &mut None,
                    )
                    .await
                    .unwrap()
                    .into_body()
                    .collect()
                    .await
                    .unwrap()
                    .to_bytes()
                })
                .await
                .unwrap();
            assert_eq!(response, expected);
        }
        peer.await.unwrap();
    })
    .await
    .expect("worker-local pool stalled");
}

#[tokio::test]
async fn shutdown_interrupts_pending_headers_across_connection_scopes() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        let mut spec = service("http");
        spec.endpoints.push(endpoint);
        let pool = Pool::new();
        let client = Client::new().unwrap();
        let shutdown = CancellationToken::new();
        let a = shutdown.child_token();
        let b = shutdown.child_token();
        let send = |cancel| {
            forward(
                &client,
                &pool,
                cancel,
                crate::pool::Backend {
                    service: &spec,
                    group: None,
                },
                Request::get("/slow").body(Body::empty()).unwrap(),
                "127.0.0.1:5555".parse().unwrap(),
                false,
            )
        };
        let observe = async {
            let (mut x, _) = origin.accept().await.unwrap();
            let (mut y, _) = origin.accept().await.unwrap();
            read_head(&mut x).await;
            read_head(&mut y).await;
            shutdown.cancel();
            for mut io in [x, y] {
                assert_eq!(io.read(&mut [0; 1]).await.unwrap(), 0);
            }
        };
        let (first, second, ()) = tokio::join!(send(&a), send(&b), observe);
        for (response, target) in [first, second] {
            assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
            assert!(!target.is_empty());
        }
    })
    .await
    .expect("shutdown did not close pending upstreams");
}
