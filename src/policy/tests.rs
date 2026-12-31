use super::*;
use axum::body::Bytes;
use axum::http::header::*;
use futures_util::stream;
use http_body_util::BodyExt;

fn policy(id: &str) -> Policy {
    Policy {
        id: id.into(),
        ..Default::default()
    }
}

fn fixture(policies: Vec<Policy>) -> Config {
    let route = Route {
        id: "api".into(),
        policy_ids: policies.iter().map(|p| p.id.clone()).collect(),
        methods: vec!["POST".into()],
        ..Default::default()
    };
    Config {
        routes: vec![route],
        policies,
        ..Default::default()
    }
}

fn dispatch(c: &Config, req: &mut Request) -> Response {
    let route = &c.routes[0];
    let incoming = origin(req.headers());
    let mut res = match Policies::new().apply(c, route, "127.0.0.1:4100".parse().unwrap(), req) {
        Ok(()) => StatusCode::OK.into_response(),
        Err(res) => res,
    };
    after(c, route, incoming.as_ref(), &mut res);
    res
}

#[test]
fn ip_filters_intersect_without_trusting_forwarded_headers() {
    let mut cidr = policy("cidr");
    cidr.allow_ips = vec!["127.0.0.0/8".into()];
    assert!(allows(&cidr, "::ffff:127.0.0.1".parse().unwrap()));
    let mut exact = policy("exact");
    exact.allow_ips = vec!["192.0.2.123".into(), "2001:db8::/32".into()];
    assert!(allows(&exact, "2001:db8::42".parse().unwrap()));
    let mut req = axum::http::Request::builder()
        .header("x-forwarded-for", "192.0.2.123")
        .body(Body::empty())
        .unwrap();
    let mut c = fixture(vec![cidr, exact]);
    assert_eq!(dispatch(&c, &mut req).status(), 403);
    c.policies[1].allow_ips.push("127.0.0.1".into());
    assert_eq!(dispatch(&c, &mut req).status(), 200);
}

#[test]
fn quota_admission_is_shared_atomic_and_expires() {
    let mut p = policy("one");
    let mut q = policy("two");
    p.rate_per_second = 1;
    q.rate_per_second = 2;
    let start = Instant::now();
    let mut window = Window {
        start,
        counts: HashMap::new(),
    };
    assert!(window.admit(&[&p, &q], start));
    assert!(!window.admit(&[&q, &p], start));
    assert!(window.admit(&[&q], start));
    assert!(!window.admit(&[&q], start));
    assert!(window.admit(&[&q, &p], start + Duration::from_secs(1)));
}

#[test]
fn headers_follow_binding_order_and_connection_cannot_erase_policy() {
    let mut p = policy("one");
    let mut q = policy("two");
    p.request_headers.insert("X-Team".into(), "first".into());
    q.request_headers.insert("x-team".into(), "last".into());
    p.response_headers.insert("X-Cache".into(), "no".into());
    let c = fixture(vec![p, q]);
    validate(&c).unwrap();
    let mut req = Request::default();
    let res = dispatch(&c, &mut req);
    assert_eq!(res.headers()["x-cache"], "no");
    assert_eq!(req.headers()["x-team"], "last");
    req.headers_mut()
        .insert(CONNECTION, HeaderValue::from_static("keep-alive, x-team"));
    assert_eq!(dispatch(&c, &mut req).status(), 400);
}

#[test]
fn business_key_required_once_and_consumed() {
    let mut fields = HeaderMap::new();
    assert_eq!(
        check_key(&mut fields, None),
        Err(StatusCode::SERVICE_UNAVAILABLE)
    );
    assert_eq!(
        check_key(&mut fields, Some("example")),
        Err(StatusCode::UNAUTHORIZED)
    );
    fields.insert(KEY_HEADER, HeaderValue::from_static("example"));
    assert_eq!(
        check_key(&mut fields, Some("another")),
        Err(StatusCode::UNAUTHORIZED)
    );
    fields.append(KEY_HEADER, HeaderValue::from_static("example"));
    assert_eq!(
        check_key(&mut fields, Some("example")),
        Err(StatusCode::UNAUTHORIZED)
    );
    fields.insert(KEY_HEADER, HeaderValue::from_static("example"));
    check_key(&mut fields, Some("example")).unwrap();
    assert!(!fields.contains_key(KEY_HEADER));
}

#[test]
fn local_preflight_checks_origin_and_route_method_without_bypassing_normal_auth() {
    let mut p = policy("cors");
    p.cors_origin = "https://portal.example".into();
    p.api_key_env = "GATEPINE_KEY_POLICY_TEST".into();
    let c = fixture(vec![p]);
    validate(&c).unwrap();
    let mut req = axum::http::Request::builder()
        .method("OPTIONS")
        .header(ORIGIN, "https://portal.example")
        .header(ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(ACCESS_CONTROL_REQUEST_HEADERS, "X-API-Key, content-type")
        .body(Body::empty())
        .unwrap();
    let res = dispatch(&c, &mut req);
    assert_eq!(res.status(), 204);
    assert_eq!(res.headers()[ACCESS_CONTROL_ALLOW_METHODS], "POST");
    assert_eq!(
        res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://portal.example"
    );
    assert_eq!(
        res.headers()[ACCESS_CONTROL_ALLOW_HEADERS],
        "X-API-Key, content-type"
    );
    req.headers_mut().insert(
        ACCESS_CONTROL_REQUEST_METHOD,
        HeaderValue::from_static("DELETE"),
    );
    assert_eq!(dispatch(&c, &mut req).status(), 403);
    req.headers_mut().insert(
        ACCESS_CONTROL_REQUEST_METHOD,
        HeaderValue::from_static("POST"),
    );
    req.headers_mut()
        .insert(ORIGIN, HeaderValue::from_static("https://other.example"));
    assert_eq!(dispatch(&c, &mut req).status(), 403);
    req.headers_mut().remove(ACCESS_CONTROL_REQUEST_METHOD);
    assert!(matches!(
        dispatch(&c, &mut req).status().as_u16(),
        401 | 503
    ));
}

#[test]
fn after_replaces_upstream_cors_even_for_error_status() {
    let mut p = policy("cors");
    p.cors_origin = "https://portal.example".into();
    let c = fixture(vec![p]);
    let mut res = StatusCode::FORBIDDEN.into_response();
    res.headers_mut()
        .insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
    res.headers_mut().insert(
        ACCESS_CONTROL_ALLOW_CREDENTIALS,
        HeaderValue::from_static("true"),
    );
    after(
        &c,
        &c.routes[0],
        Some(&HeaderValue::from_static("https://portal.example")),
        &mut res,
    );
    assert_eq!(res.status(), 403);
    assert_eq!(
        res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://portal.example"
    );
    assert!(!res.headers().contains_key(ACCESS_CONTROL_ALLOW_CREDENTIALS));
}

#[tokio::test]
async fn strictest_body_limit_checks_both_known_and_unknown_sizes() {
    let mut p = policy("one");
    let mut q = policy("two");
    p.max_body_bytes = 4;
    q.max_body_bytes = 3;
    let c = fixture(vec![p, q]);
    let mut known = Request::new(Body::from("four"));
    assert_eq!(dispatch(&c, &mut known).status(), 413);
    let mut declared = axum::http::Request::builder()
        .header(CONTENT_LENGTH, "4")
        .body(Body::empty())
        .unwrap();
    assert_eq!(dispatch(&c, &mut declared).status(), 413);
    let mut req = Request::new(Body::from_stream(stream::iter([
        Ok::<_, std::io::Error>(Bytes::from_static(b"ab")),
        Ok(Bytes::from_static(b"cd")),
    ])));
    assert_eq!(dispatch(&c, &mut req).status(), 200);
    assert_eq!(
        req.body_mut()
            .frame()
            .await
            .unwrap()
            .unwrap()
            .data_ref()
            .unwrap(),
        "ab"
    );
    assert!(req.body_mut().frame().await.unwrap().is_err());
}

#[test]
fn reject_invalid_references_secret_names_and_conflicts() {
    let mut p = policy("a");
    let mut q = policy("b");
    p.cors_origin = "*".into();
    q.cors_origin = "https://portal.example".into();
    let mut c = fixture(vec![p, q]);
    assert!(validate(&c).is_err());
    c.policies[1].cors_origin.clear();
    validate(&c).unwrap();
    c.policies[0].api_key_env = "OTHER".into();
    assert!(validate(&c).is_err());
    c.policies[0].api_key_env.clear();
    c.routes[0].policy_ids.push("a".into());
    assert!(validate(&c).is_err());
    c.routes[0].policy_ids[2] = "missing".into();
    assert!(validate(&c).is_err());
}

#[test]
fn reject_protected_and_malformed_header_settings() {
    let mut c = fixture(vec![policy("headers")]);
    for (k, v) in [
        ("Host", "example.org"),
        ("Transfer-Encoding", "test"),
        ("x-a", "one\ntwo"),
        ("X-Forwarded-For", "127.0.0.1"),
        ("Set-Cookie", "x"),
    ] {
        c.policies[0].request_headers = BTreeMap::from([(k.into(), v.into())]);
        assert!(validate(&c).is_err());
    }
    c.policies[0].request_headers.clear();
    c.policies[0].response_headers =
        BTreeMap::from([("X-Team".into(), "a".into()), ("x-team".into(), "b".into())]);
    assert!(validate(&c).is_err());
}

#[test]
fn route_denials_take_priority_and_match_mapped_peers() {
    let mut allow = policy("allow");
    allow.allow_ips = vec!["127.0.0.0/8".into()];
    allow.deny_ips = vec!["::ffff:127.0.0.1/128".into()];
    let mut c = fixture(vec![allow]);
    validate(&c).unwrap();
    assert_eq!(dispatch(&c, &mut Request::default()).status(), 403);
    c.policies[0].allow_ips.clear();
    c.policies[0].deny_ips = vec!["127.0.0.0/8".into()];
    assert!(!allows(&c.policies[0], "::ffff:127.0.0.1".parse().unwrap()));
    assert!(allows(&c.policies[0], "::1".parse().unwrap()));
    c.policies[0].deny_ips = vec!["192.0.2.0/40".into()];
    assert!(validate(&c).is_err());
    c.policies[0].deny_ips = vec!["127.0.0.1".into(); 257];
    assert!(validate(&c).is_err());
}

fn browser_policy() -> Policy {
    Policy {
        cors_origins: vec!["https://one.example".into(), "https://two.example".into()],
        cors_headers: vec!["X-App".into(), "content-type".into()],
        cors_max_age: 900,
        cors_credentials: true,
        ..policy("browser")
    }
}

#[test]
fn preflight_checks_requested_headers_and_hides_denied_grants() {
    let mut c = fixture(vec![browser_policy()]);
    validate(&c).unwrap();
    let mut req = axum::http::Request::builder()
        .method("OPTIONS")
        .header(ORIGIN, "https://two.example")
        .header(ACCESS_CONTROL_REQUEST_METHOD, "POST")
        .header(ACCESS_CONTROL_REQUEST_HEADERS, "x-app, Content-Type")
        .body(Body::empty())
        .unwrap();
    let res = dispatch(&c, &mut req);
    assert_eq!(res.status(), 204);
    assert_eq!(
        res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://two.example"
    );
    assert_eq!(res.headers()[ACCESS_CONTROL_ALLOW_CREDENTIALS], "true");
    assert_eq!(
        res.headers()[ACCESS_CONTROL_ALLOW_HEADERS],
        "x-app, Content-Type"
    );
    assert_eq!(res.headers()[ACCESS_CONTROL_MAX_AGE], "900");
    assert!(
        res.headers()[VARY]
            .to_str()
            .unwrap()
            .contains("Access-Control-Request-Headers")
    );
    c.policies[0].cors_max_age = 0;
    assert!(
        !dispatch(&c, &mut req)
            .headers()
            .contains_key(ACCESS_CONTROL_MAX_AGE)
    );
    for (fields, status) in [("x-app, x-billing", 403), ("x-app, ", 400), ("*", 400)] {
        req.headers_mut().insert(
            ACCESS_CONTROL_REQUEST_HEADERS,
            HeaderValue::from_static(fields),
        );
        let res = dispatch(&c, &mut req);
        assert_eq!(res.status(), status);
        assert!(!res.headers().contains_key(ACCESS_CONTROL_ALLOW_CREDENTIALS));
        assert!(!res.headers().contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
        assert!(res.headers().contains_key(VARY));
    }
}

#[test]
fn cors_uses_original_origin_and_preserves_cache_variants() {
    let mut p = browser_policy();
    p.request_headers
        .insert("origin".into(), "https://one.example".into());
    let c = fixture(vec![p]);
    let mut req = axum::http::Request::builder()
        .header(ORIGIN, "https://two.example")
        .body(Body::empty())
        .unwrap();
    let res = dispatch(&c, &mut req);
    assert_eq!(req.headers()[ORIGIN], "https://one.example");
    assert_eq!(
        res.headers()[ACCESS_CONTROL_ALLOW_ORIGIN],
        "https://two.example"
    );
    assert!(!res.headers().contains_key(ACCESS_CONTROL_MAX_AGE));
    req.headers_mut()
        .append(ORIGIN, HeaderValue::from_static("https://two.example"));
    assert!(origin(req.headers()).is_none());
    for actual in [
        None,
        Some(&HeaderValue::from_static("https://other.example")),
    ] {
        let mut res = StatusCode::OK.into_response();
        res.headers_mut()
            .insert(VARY, HeaderValue::from_static("Accept-Encoding"));
        res.headers_mut()
            .insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
        res.headers_mut().insert(
            ACCESS_CONTROL_ALLOW_CREDENTIALS,
            HeaderValue::from_static("true"),
        );
        after(&c, &c.routes[0], actual, &mut res);
        assert!(!res.headers().contains_key(ACCESS_CONTROL_ALLOW_ORIGIN));
        assert!(!res.headers().contains_key(ACCESS_CONTROL_ALLOW_CREDENTIALS));
        assert_eq!(
            res.headers().get_all(VARY).iter().collect::<Vec<_>>(),
            ["Accept-Encoding", "Origin"]
        );
    }
}

#[test]
fn cors_binding_equivalence_ignores_list_order_and_header_case() {
    let a = browser_policy();
    let mut b = a.clone();
    b.id = "other".into();
    b.cors_origins.reverse();
    b.cors_headers = vec!["Content-Type".into(), "x-app".into()];
    let mut c = fixture(vec![a, b]);
    validate(&c).unwrap();
    c.policies[1].cors_max_age = 60;
    assert!(validate(&c).is_err());
    c.policies[1].cors_max_age = 900;
    c.policies[0].cors_origins.truncate(1);
    c.policies[1].cors_origins.clear();
    c.policies[1].cors_origin = "https://one.example".into();
    validate(&c).unwrap();
    c.policies[0].cors_credentials = false;
    assert!(validate(&c).is_err());
}

#[test]
fn reject_ambiguous_wildcards_and_orphan_cors_settings() {
    let mut p = browser_policy();
    let invalid = |p: &Policy| validate(&fixture(vec![p.clone()])).is_err();
    p.cors_origins.push("*".into());
    assert!(invalid(&p));
    p.cors_origins = vec!["*".into()];
    assert!(invalid(&p));
    p.cors_credentials = false;
    assert!(!invalid(&p));
    p.cors_max_age = 86401;
    assert!(invalid(&p));
    p.cors_max_age = 0;
    p.cors_headers.push("x-app".into());
    assert!(invalid(&p));
    p.cors_headers = vec!["*".into()];
    assert!(invalid(&p));
    p.cors_headers = vec!["X-B".into()];
    p.cors_origins.clear();
    assert!(invalid(&p));
    p.cors_origin = "https://one.example".into();
    p.cors_origins = vec![p.cors_origin.clone()];
    assert!(invalid(&p));
    p.cors_origins.clear();
    p.cors_headers.clear();
    p.cors_origin = "https://one.example/".into();
    assert!(invalid(&p));
}

#[test]
fn ai_consumer_uses_exactly_one_credential_and_consumes_it() {
    let mut headers = HeaderMap::new();
    headers.insert(AUTHORIZATION, HeaderValue::from_static("bEaReR sample"));
    ai_credential(&mut headers).unwrap();
    check_key(&mut headers, Some("sample")).unwrap();
    assert!(headers.is_empty());
    for invalid in [
        "Basic sample",
        "Bearer",
        "Bearer ",
        "Bearer  sample",
        "Bearer a b",
    ] {
        headers.insert(AUTHORIZATION, HeaderValue::from_static(invalid));
        assert_eq!(ai_credential(&mut headers), Err(StatusCode::UNAUTHORIZED));
    }
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer sample"));
    headers.append(AUTHORIZATION, HeaderValue::from_static("Bearer sample"));
    assert_eq!(ai_credential(&mut headers), Err(StatusCode::UNAUTHORIZED));
    headers.insert(AUTHORIZATION, HeaderValue::from_static("Bearer sample"));
    headers.insert(KEY_HEADER, HeaderValue::from_static("sample"));
    assert_eq!(ai_credential(&mut headers), Err(StatusCode::UNAUTHORIZED));
    headers.remove(AUTHORIZATION);
    ai_credential(&mut headers).unwrap();
    check_key(&mut headers, Some("sample")).unwrap();
    assert!(headers.is_empty());
}
