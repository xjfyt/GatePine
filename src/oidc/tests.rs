use super::*;
use axum::{body::Body, http::Request};
use std::{
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};
use tower::ServiceExt;
use url::Url;

#[test]
fn duplicate_cookie_is_ambiguous() {
    let mut headers = HeaderMap::new();
    let value = "a".repeat(64);
    let cookie_line = format!("private=ignored; {FLOW}={value}");
    headers.append(header::COOKIE, cookie_line.parse().unwrap());
    assert_eq!(cookie(&headers, FLOW), Some(value.as_str()));
    headers.append(header::COOKIE, cookie_line.parse().unwrap());
    assert!(cookie(&headers, FLOW).is_none());
}

fn auth(provider: Option<Provider>) -> Arc<Auth> {
    let mut auth = Auth::open(Path::new(":memory:")).unwrap();
    auth.oidc = provider;
    Arc::new(auth)
}

#[tokio::test]
async fn disabled_routes_are_inaccessible() {
    let app = router(auth(None));
    for (path, method) in [("login", "GET"), ("callback", "GET"), ("exchange", "POST")] {
        let request = Request::builder()
            .method(method)
            .uri(format!("/oidc/{path}"))
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(request).await.unwrap();
        assert_eq!(res.status(), StatusCode::NOT_FOUND);
    }
}

#[tokio::test]
async fn same_origin_exchange_consumes_ticket_even_for_unlinked_subjects() {
    let provider = Provider::fixture("https://id.example");
    let ticket = provider.tickets.insert("subject".into()).unwrap();
    let origin = provider.origin.clone();
    let app = router(auth(Some(provider)));
    for (source, status) in [
        ("https://other.example", StatusCode::FORBIDDEN),
        (origin.as_str(), StatusCode::FORBIDDEN),
        (origin.as_str(), StatusCode::UNAUTHORIZED),
    ] {
        let request = Request::post("/oidc/exchange")
            .header(header::ORIGIN, source)
            .header(header::COOKIE, format!("{TICKET}={ticket}"))
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let res = app.clone().oneshot(request).await.unwrap();
        assert_eq!(res.status(), status);
        if source == origin {
            let clear = res.headers()[header::SET_COOKIE].to_str().unwrap();
            assert!(
                clear.contains("Max-Age=0")
                    && clear.contains("SameSite=Strict")
                    && clear.contains("Secure")
            );
        }
    }
}

#[tokio::test]
async fn authorization_requires_original_browser_and_matching_state_once() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let issuer = format!("http://{}", listener.local_addr().unwrap());
    let meta = json!({
        "issuer":issuer,"authorization_endpoint":format!("{issuer}/authorize"),
        "token_endpoint":format!("{issuer}/token"),"jwks_uri":format!("{issuer}/keys"),
        "response_types_supported":["code"],"subject_types_supported":["public"],
        "id_token_signing_alg_values_supported":["RS256"]
    });
    let calls = Arc::new(AtomicUsize::new(0));
    let counter = calls.clone();
    let idp = Router::new()
        .route(
            "/.well-known/openid-configuration",
            get(async move || Json(meta.clone())),
        )
        .route("/keys", get(async || Json(json!({"keys":[]}))))
        .route(
            "/token",
            post(async move || {
                counter.fetch_add(1, Ordering::Relaxed);
                StatusCode::BAD_REQUEST
            }),
        );
    let server = tokio::spawn(async move { axum::serve(listener, idp).await.unwrap() });
    let app = router(auth(Some(Provider::fixture(&issuer))));
    let start = app
        .clone()
        .oneshot(Request::get("/oidc/login").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(start.status(), StatusCode::SEE_OTHER);
    let url = Url::parse(start.headers()[header::LOCATION].to_str().unwrap()).unwrap();
    let params = url
        .query_pairs()
        .collect::<std::collections::HashMap<_, _>>();
    assert_eq!(params["code_challenge_method"], "S256");
    assert!(!params["nonce"].is_empty());
    assert!(!params.contains_key("client_secret"));
    let attributes = start.headers()[header::SET_COOKIE].to_str().unwrap();
    assert!(
        attributes.contains("HttpOnly")
            && attributes.contains("SameSite=Lax")
            && attributes.contains("Secure")
    );
    let cookie = attributes.split(';').next().unwrap();
    let state = &params["state"];
    assert!(!cookie.contains(state.as_ref()));
    let query = format!("state={state}&code=fixture");
    for (key, query, expected) in [
        ("", query.as_str(), 0),
        (cookie, "state=other&code=fixture", 0),
        (cookie, "state=other&state=duplicate&code=fixture", 0),
        (cookie, query.as_str(), 1),
        (cookie, query.as_str(), 1),
    ] {
        let request = Request::get(format!("/oidc/callback?{query}"))
            .header(header::COOKIE, key)
            .body(Body::empty())
            .unwrap();
        let res = app.clone().oneshot(request).await.unwrap();
        assert_eq!(res.headers()[header::LOCATION], "/#oidc-error");
        assert_eq!(calls.load(Ordering::Relaxed), expected);
    }
    server.abort();
}
