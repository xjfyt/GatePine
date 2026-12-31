use super::*;
use axum::http::{HeaderMap, HeaderValue};
use http_body_util::BodyExt;

#[test]
fn hop_fields_and_forwarded_identity_are_replaced() {
    let mut headers = HeaderMap::new();
    for (name, value) in [
        ("connection", "keep-alive, Foo"),
        ("connection", "BAr, te"),
        ("foo", "a"),
        ("bar", "b"),
        ("keep-alive", "timeout=1"),
        ("transfer-encoding", "chunked"),
        ("te", "gzip, trailers"),
        ("forwarded", "by=b"),
        ("x-forwarded-for", "192.0.2.1"),
        ("x-forwarded-prefix", "/other"),
        ("authorization", "Keep"),
        ("proxy-authorization", "Drop"),
        ("proxy-connection", "Drop"),
    ] {
        headers.append(name, HeaderValue::from_static(value));
    }
    headers::prepare(
        &mut headers,
        Some(HeaderValue::from_static("app.example.org:443")),
        "[::1]:512".parse().unwrap(),
        true,
        false,
    )
    .unwrap();
    assert_eq!(headers.len(), 6);
    assert_eq!(headers["te"], "trailers");
    assert_eq!(headers["authorization"], "Keep");
    assert_eq!(headers["x-forwarded-host"], "app.example.org:443");
    assert_eq!(headers["x-forwarded-for"], "::1");
    assert_eq!(headers["x-real-ip"], "::1");
    assert_eq!(headers["x-forwarded-proto"], "https");
}

#[test]
fn replay_preserves_only_the_generated_id_extension() {
    let mut req = Request::new(Body::empty());
    let id = crate::web::RequestId::generate();
    req.extensions_mut().insert(id);
    req.extensions_mut().insert(OriginOnly);
    let retry = replay(&req).unwrap();
    assert_eq!(
        retry
            .extensions()
            .get::<crate::web::RequestId>()
            .unwrap()
            .header(),
        id.header()
    );
    assert!(retry.extensions().get::<OriginOnly>().is_none());
}

#[test]
fn replay_never_repeats_writes_streams_or_upgrades() {
    let mut r = Request::new(Body::empty());
    *r.uri_mut() = "/a?b=1".parse().unwrap();
    assert_eq!(replay(&r).unwrap().uri(), r.uri());
    *r.method_mut() = Method::POST;
    assert!(replay(&r).is_none());
    *r.method_mut() = Method::GET;
    *r.body_mut() = Body::from("test");
    assert!(replay(&r).is_none());
    *r.body_mut() = Body::empty();
    r.headers_mut().insert(
        "connection",
        HeaderValue::from_static("keep-alive, Upgrade"),
    );
    r.headers_mut()
        .insert("upgrade", HeaderValue::from_static("WebSocket"));
    assert!(replay(&r).is_none());
}

#[test]
fn format_endpoint_addresses() {
    assert_eq!(client::address("::1", 443), "[::1]:443");
    assert_eq!(client::address("[::1]", 443), "[::1]:443");
    assert_eq!(
        client::address("site.example.org", 443),
        "site.example.org:443"
    );
}

#[tokio::test]
async fn real_http1_preserves_path_query_status_and_separates_virtual_host() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new()
        .route(
            "/ready",
            axum::routing::get(|| async { StatusCode::NO_CONTENT }),
        )
        .route(
            "/waiting",
            axum::routing::get(|| async { StatusCode::SERVICE_UNAVAILABLE }),
        )
        .fallback(|r: Request| async move {
            let uri = r.uri().to_string();
            let host = r.headers()["host"].to_str().unwrap().to_owned();
            let proto = r.headers()["x-forwarded-proto"]
                .to_str()
                .unwrap()
                .to_owned();
            let body = r.into_body().collect().await.unwrap().to_bytes();
            (
                StatusCode::NOT_FOUND,
                [("connection", "extra"), ("extra", "delete")],
                format!("{host} {proto} {uri} {}", String::from_utf8_lossy(&body)),
            )
        });
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let mut service = Service {
        protocol: "http".into(),
        ..Default::default()
    };
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: addr.port(),
        ..Default::default()
    };
    let client = Client::new().unwrap();
    for preserve in [false, true] {
        service.preserve_host = preserve;
        let mut req = Request::new(Body::from("hello"));
        *req.method_mut() = Method::POST;
        *req.uri_mut() = "/orders?x=1&x=2%20a".parse().unwrap();
        req.headers_mut()
            .insert("host", HeaderValue::from_static("example.invalid:8443"));
        let reply = exchange(
            &client,
            &CancellationToken::new(),
            &service,
            &endpoint,
            req,
            addr,
            true,
            &mut None,
        )
        .await
        .unwrap();
        assert_eq!(reply.status(), StatusCode::NOT_FOUND);
        assert!(!reply.headers().contains_key("extra"));
        let authority = if preserve {
            "example.invalid:8443".to_string()
        } else {
            addr.to_string()
        };
        let expected = format!("{authority} https /orders?x=1&x=2%20a hello");
        assert_eq!(
            reply.into_body().collect().await.unwrap().to_bytes(),
            expected
        );
    }
    service.health_path = "/ready".into();
    assert!(client.probe(&service, &endpoint).await);
    service.health_path = "/waiting".into();
    assert!(!client.probe(&service, &endpoint).await);
    task.abort();
}

#[tokio::test]
async fn body_limit_error_survives_client_error_chain() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let app = axum::Router::new().fallback(|r: Request| async move {
        let _ = r.into_body().collect().await;
        StatusCode::NO_CONTENT
    });
    let task = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let service = Service {
        protocol: "http".into(),
        ..Default::default()
    };
    let endpoint = Endpoint {
        host: "127.0.0.1".into(),
        port: addr.port(),
        ..Default::default()
    };
    let stream = Body::from_stream(futures_util::stream::once(async {
        Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"hello"))
    }));
    let mut req = Request::new(Body::new(http_body_util::Limited::new(stream, 3)));
    *req.method_mut() = Method::POST;
    let err = exchange(
        &Client::new().unwrap(),
        &CancellationToken::new(),
        &service,
        &endpoint,
        req,
        addr,
        false,
        &mut None,
    )
    .await
    .unwrap_err();
    assert!(
        err.chain()
            .any(|e| e.is::<http_body_util::LengthLimitError>()),
        "{err:?}"
    );
    task.abort();
}

#[test]
fn forwarded_names_replace_all_untrusted_values_and_preserve_upgrade_rules() {
    let mut fields = HeaderMap::new();
    for name in [
        "x-real-ip",
        "x-forwarded-for",
        "x-forwarded-proto",
        "x-forwarded-host",
    ] {
        fields.append(name, HeaderValue::from_static("first"));
        fields.append(name, HeaderValue::from_static("second"));
    }
    fields.insert(
        "connection",
        HeaderValue::from_static("keep-alive, Upgrade"),
    );
    assert!(!headers::is_websocket(&fields));
    fields.append("upgrade", HeaderValue::from_static("h2c"));
    fields.append("upgrade", HeaderValue::from_static("WebSocket"));
    assert!(headers::is_websocket(&fields));
    headers::prepare(
        &mut fields,
        Some(HeaderValue::from_static("app.test:8080")),
        "127.0.0.2:5600".parse().unwrap(),
        false,
        true,
    )
    .unwrap();
    assert!(headers::is_websocket(&fields));
    for (name, expected) in [
        ("x-real-ip", "127.0.0.2"),
        ("x-forwarded-for", "127.0.0.2"),
        ("x-forwarded-proto", "http"),
        ("x-forwarded-host", "app.test:8080"),
        ("connection", "upgrade"),
        ("upgrade", "websocket"),
    ] {
        assert_eq!(fields.get_all(name).iter().count(), 1);
        assert_eq!(fields[name], expected);
    }
}
