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
use std::{convert::Infallible, io::ErrorKind};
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
async fn websocket_upgrade_bridges_both_directions() {
    timeout(BUDGET, async {
        let (origin, endpoint) = listen().await;
        let (gateway, _) = listen().await;
        let addr = gateway.local_addr().unwrap();

        // A masked "ok" from the browser, an unmasked "hi" from the server.
        const HI: [u8; 4] = [0x81, 2, b'h', b'i'];
        const OK: [u8; 8] = [0x81, 0x82, 1, 2, 3, 4, b'o' ^ 1, b'k' ^ 2];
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
        });

        let gateway = tokio::spawn(async move {
            let (stream, peer) = gateway.accept().await.unwrap();
            let client = Client::new().unwrap();
            let http = service("http");
            let proxy = service_fn(|request: Request<Incoming>| async {
                let response = exchange(
                    &client,
                    CancellationToken::new(),
                    &http,
                    &endpoint,
                    request.map(Body::new),
                    peer,
                    false,
                )
                .await
                .unwrap();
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
            // A periodic heartbeat also wakes an HTTP dispatcher parked on socket IO.
            loop {
                tokio::select! {
                    closed = stream.read_u8() => {
                        let err = closed.unwrap_err();
                        assert!(matches!(
                            err.kind(),
                            ErrorKind::UnexpectedEof | ErrorKind::ConnectionReset
                        ));
                        break;
                    }
                    () = tokio::time::sleep(Duration::from_millis(50)) => {
                        if let Err(err) = stream.write_all(b"3\r\n:\n\n\r\n").await {
                            assert!(matches!(
                                err.kind(),
                                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset
                            ));
                            break;
                        }
                    }
                }
            }
        });
        let client = Client::new().unwrap();
        let request = http::Request::get("/events?after=3")
            .header(HOST, "events.example")
            .header("x-forwarded-for", "192.0.2.2")
            .body(Body::empty())
            .unwrap();
        let mut response = exchange(
            &client,
            CancellationToken::new(),
            &service("http"),
            &endpoint,
            request,
            "127.0.0.1:5000".parse().unwrap(),
            true,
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
        CancellationToken::new(),
        &service,
        &endpoint,
        request,
        "127.0.0.1:5000".parse().unwrap(),
        true,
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
