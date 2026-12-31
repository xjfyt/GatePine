//! One-shot loopback peers. Use real TCP rather than intercepting the HTTP client.
use super::*;
use crate::model::HostHeader;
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
        let index = crate::index::Index::published(&config, &pool);
        assert_eq!(pool.service_limits(&config)[0]["inFlight"], 1);
        assert_eq!(pool.health(&config, &index)[0]["inFlight"], 1);
        drop(browser);
        while pool.service_limits(&config)[0]["inFlight"] != 0
            || pool.health(&config, &index)[0]["inFlight"] != 0
        {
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

fn h2_origin_tls(hostname: &str) -> (Client, tokio_rustls::TlsAcceptor) {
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
    (client, tokio_rustls::TlsAcceptor::from(Arc::new(config)))
}

#[tokio::test]
async fn tls_dials_endpoint_with_configured_sni_and_negotiates_h2() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        let hostname = "grpc.internal.example";
        let (client, accept) = h2_origin_tls(hostname);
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
async fn health_host_selects_the_http_site_without_changing_business_traffic() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        let default_host = origin.local_addr().unwrap().to_string();
        let app = axum::Router::new().fallback(|req: Request| async move {
            let host = req.headers()[HOST].to_str().unwrap();
            match (req.uri().path(), host) {
                ("/ready", "status.example:8443") => StatusCode::OK.into_response(),
                ("/ready", _) => StatusCode::NOT_FOUND.into_response(),
                _ => {
                    assert_eq!(req.headers()["x-forwarded-host"], "Shop.Example.:80");
                    host.to_owned().into_response()
                }
            }
        });
        let task = tokio::spawn(async move { axum::serve(origin, app).await.unwrap() });
        let client = Client::new().unwrap();
        let mut spec = service("http");
        spec.health_path = "/ready".into();
        let fixed = HostHeader::Fixed {
            value: "Shop.Example.:80".into(),
        };
        for (preserve, rule, want) in [
            (false, None, default_host.as_str()),
            (true, None, "Shop.Example."),
            (false, Some(fixed), "Shop.Example.:80"),
            (
                false,
                Some(HostHeader::RequestAuthority {}),
                "Shop.Example.:80",
            ),
            (false, Some(HostHeader::RequestName {}), "shop.example"),
            (true, None, "Shop.Example."),
        ] {
            spec.preserve_host = preserve;
            spec.host_header = rule.map(Box::new);
            spec.health_host.clear();
            assert!(!client.probe(&spec, &endpoint).await);
            spec.health_host = "status.example:8443".into();
            assert!(client.probe(&spec, &endpoint).await);
            let request = Request::get("/orders")
                .header(HOST, "Shop.Example.:80")
                .header("x-forwarded-host", "untrusted.example")
                .header("connection", "host, x-forwarded-host")
                .body(Body::empty())
                .unwrap();
            let reply = exchange(
                &client,
                &CancellationToken::new(),
                &spec,
                &endpoint,
                request,
                "127.0.0.1:5000".parse().unwrap(),
                false,
                &mut None,
            )
            .await
            .unwrap();
            assert_eq!(reply.into_body().collect().await.unwrap().to_bytes(), want);
            spec.health_host = "other.example".into();
            assert!(!client.probe(&spec, &endpoint).await);
        }
        task.abort();
    })
    .await
    .expect("virtual host probe stalled");
}

#[tokio::test]
async fn health_host_controls_h2_authority_but_never_tls_sni_or_the_dial_address() {
    timeout(BUDGET, async {
        for protocol in ["https", "h2c"] {
            let (origin, endpoint) = listen().await;
            let identity = "origin.internal.example";
            let (client, accept) = h2_origin_tls(identity);
            let peer = tokio::spawn(async move {
                let (stream, _) = origin.accept().await.unwrap();
                let responder = service_fn(|req: Request<Incoming>| async move {
                    assert_eq!(
                        req.uri().authority().unwrap().as_str(),
                        "status.example:9443"
                    );
                    assert_eq!(req.uri().path(), "/ready");
                    Ok::<_, Infallible>(StatusCode::NO_CONTENT.into_response())
                });
                let h2 = http2::Builder::new(TokioExecutor::new());
                if protocol == "https" {
                    let tls = accept.accept(stream).await.unwrap();
                    assert_eq!(tls.get_ref().1.server_name(), Some(identity));
                    h2.serve_connection(TokioIo::new(tls), responder)
                        .await
                        .unwrap();
                } else {
                    h2.serve_connection(TokioIo::new(stream), responder)
                        .await
                        .unwrap();
                }
            });
            let mut spec = service(protocol);
            if protocol == "https" {
                spec.server_name = identity.into();
            }
            spec.health_path = "/ready".into();
            spec.health_host = "status.example:9443".into();
            spec.host_header = Some(Box::new(HostHeader::Fixed {
                value: "business.example:443".into(),
            }));
            assert!(client.probe(&spec, &endpoint).await);
            drop(client);
            peer.await.unwrap();
        }
    })
    .await
    .expect("HTTP/2 authority probe stalled");
}

fn dns_origin(
    listener: TcpListener,
    label: &'static str,
    h2c: bool,
    release: Arc<tokio::sync::Notify>,
) -> tokio::task::JoinHandle<()> {
    use futures_util::{StreamExt, stream};
    tokio::spawn(async move {
        let mut peers = tokio::task::JoinSet::new();
        loop {
            let (stream, _) = listener.accept().await.unwrap();
            let release = release.clone();
            peers.spawn(async move {
                let handler = service_fn(move |req: Request<Incoming>| {
                    let release = release.clone();
                    async move {
                        let body = if req.uri().path() == "/hold" {
                            let start =
                                stream::iter([Ok::<_, Infallible>(Bytes::from("started:"))]);
                            let tail = stream::once(async move {
                                release.notified().await;
                                Ok::<_, Infallible>(Bytes::from(label))
                            });
                            Body::from_stream(start.chain(tail))
                        } else {
                            Body::from(label)
                        };
                        Ok::<_, Infallible>(Response::new(body))
                    }
                });
                let io = TokioIo::new(stream);
                if h2c {
                    let _ = http2::Builder::new(TokioExecutor::new())
                        .serve_connection(io, handler)
                        .await;
                } else {
                    let _ = http1::Builder::new().serve_connection(io, handler).await;
                }
            });
        }
    })
}

async fn dns_cutover(protocol: &str) {
    let (a, mut endpoint) = listen().await;
    // Linux usually has the full loopback /8. macOS may only have .1 and ::1.
    let b = match TcpListener::bind(("127.0.0.2", endpoint.port)).await {
        Ok(listener) => listener,
        Err(_) => TcpListener::bind(("::1", endpoint.port)).await.unwrap(),
    };
    let ip_a = a.local_addr().unwrap().ip();
    let ip_b = b.local_addr().unwrap().ip();
    let release = Arc::new(tokio::sync::Notify::new());
    let h2c = protocol == "h2c";
    let origin_a = dns_origin(a, "A", h2c, release.clone());
    let origin_b = dns_origin(b, "B", h2c, release.clone());
    let resolver = crate::pool::Resolver::default();
    endpoint.host = "origin.test".into();
    resolver.set_answers(&endpoint.host, &[ip_a]).await;
    let client = Client::with_roots(resolver.clone(), None).unwrap();
    let spec = service(protocol);
    let get = async |path: &str| {
        let req = Request::get(path).body(Body::empty()).unwrap();
        exchange(
            &client,
            &CancellationToken::new(),
            &spec,
            &endpoint,
            req,
            "127.0.0.1:5000".parse().unwrap(),
            false,
            &mut None,
        )
        .await
        .unwrap()
        .into_body()
    };
    let held = get("/hold").await;
    // A is still serving requests. Leave a reusable connection in its pool
    // and hold a strong reference so a stale weak hint would still upgrade.
    assert_eq!(get("/").await.collect().await.unwrap().to_bytes(), "A");
    let old = client
        .upstream(&spec, &endpoint, None, false)
        .await
        .unwrap();
    resolver.set_answers(&endpoint.host, &[ip_b]).await;
    assert_eq!(get("/").await.collect().await.unwrap().to_bytes(), "B");
    drop(old);
    release.notify_one();
    assert_eq!(held.collect().await.unwrap().to_bytes(), "started:A");
    assert_eq!(get("/").await.collect().await.unwrap().to_bytes(), "B");
    let stats = client.pool_stats();
    assert_eq!(stats["registered"], 1);
    assert_eq!(stats["created"], 1);
    assert_eq!(stats["evicted"], 0);
    origin_a.abort();
    origin_b.abort();
}

#[tokio::test]
async fn dns_switches_http1_away_from_an_idle_socket_and_drains_old_downloads() {
    timeout(BUDGET, dns_cutover("http")).await.unwrap();
}

#[tokio::test]
async fn dns_switches_new_h2_streams_while_an_old_stream_remains_active() {
    timeout(BUDGET, dns_cutover("h2c")).await.unwrap();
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
            .await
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
async fn replay_keeps_the_fixed_host_and_logs_the_actual_second_endpoint() {
    timeout(BUDGET, async {
        let (first, primary) = listen().await;
        let (second, secondary) = listen().await;
        let expected = second.local_addr().unwrap().to_string();
        let origin = tokio::spawn(async move {
            for (listener, success) in [(first, false), (second, true)] {
                let (mut stream, _) = listener.accept().await.unwrap();
                let head = read_head(&mut stream).await;
                assert!(head.starts_with("get /retry?x=1 http/1.1"));
                assert!(head.contains("\r\nhost: site.internal:80\r\n"));
                assert!(head.contains("\r\nx-forwarded-host: public.example:8181\r\n"));
                if success {
                    stream
                        .write_all(b"HTTP/1.1 204 No Content\r\n\r\n")
                        .await
                        .unwrap();
                }
            }
        });
        let upstream = Service {
            id: "orders".into(),
            retries: 1,
            endpoints: vec![primary, secondary],
            host_header: Some(Box::new(HostHeader::Fixed {
                value: "site.internal:80".into(),
            })),
            ..service("http")
        };
        let request = Request::get("/retry?x=1")
            .header(HOST, "public.example:8181")
            .body(Body::empty())
            .unwrap();
        let (response, target) = forward(
            &Client::new().unwrap(),
            &Pool::new(),
            &CancellationToken::new(),
            crate::pool::Backend {
                service: &upstream,
                group: None,
            },
            request,
            "127.0.0.1:5555".parse().unwrap(),
            false,
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(target, expected);
        origin.await.unwrap();
    })
    .await
    .expect("second origin never received the replay");
}

#[tokio::test]
async fn internal_requests_reject_business_host_rules_before_acquiring_any_pool() {
    let client = Client::new().unwrap();
    let shutdown = CancellationToken::new();
    let (origin, endpoint) = listen().await;
    drop(origin);
    let upstream = Service {
        aggregate_paths: vec!["/data".into()],
        endpoints: vec![endpoint.clone()],
        host_header: Some(Box::new(HostHeader::Fixed {
            value: "site.internal".into(),
        })),
        ..service("http")
    };
    let request = Request::post("/v1/messages")
        .extension(OriginOnly)
        .body(Body::empty())
        .unwrap();
    assert!(
        exchange(
            &client,
            &shutdown,
            &upstream,
            &endpoint,
            request,
            "127.0.0.1:5500".parse().unwrap(),
            false,
            &mut None,
        )
        .await
        .is_err()
    );
    assert!(
        read_json(
            &client,
            &Pool::new(),
            &shutdown,
            crate::pool::Backend {
                service: &upstream,
                group: None
            },
            "/data",
        )
        .await
        .is_none()
    );
    assert_eq!(client.pool_stats()["created"], 0);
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
