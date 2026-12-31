use super::{normalize_path, rewrite, select, validate};
use crate::model::{Config, Route};
use axum::http::HeaderMap;
use serde_json::json;

fn site(id: &str, host: &str, prefix: &str) -> Route {
    Route {
        id: id.into(),
        listener_id: "web".into(),
        host: host.into(),
        path_prefix: prefix.into(),
        action: "proxy".into(),
        service_id: "origin".into(),
        ..Default::default()
    }
}

fn web(routes: Vec<Route>) -> Config {
    serde_json::from_value(json!({
        "listeners": [{"id":"web","bind":"127.0.0.1","port":8080,"protocol":"http"}],
        "services": [{"id":"origin","protocol":"http",
                      "endpoints":[{"host":"127.0.0.1","port":3000}]}],
        "routes": routes
    }))
    .unwrap()
}

fn http<'a>(cfg: &'a Config, host: &str, path: &str) -> Option<&'a str> {
    select(cfg, "web", host, path, "GET", &HeaderMap::new(), "").map(|r| r.id.as_str())
}

#[test]
fn listener_then_site_then_path_without_cross_site_fallback() {
    let mut cfg = web(vec![
        site("fallback", "*", "/"),
        site("tenant", "*.example.org", "/"),
        site("api", "api.example.org", "/v1"),
    ]);
    let mut other = cfg.listeners[0].clone();
    other.id = "internal".into();
    other.port = 8081;
    cfg.listeners.push(other);
    let mut internal = site("private", "api.example.org", "/");
    internal.listener_id = "internal".into();
    cfg.routes.push(internal);
    validate(&cfg).unwrap();
    assert_eq!(http(&cfg, "API.EXAMPLE.ORG", "/v1"), Some("api"));
    assert_eq!(http(&cfg, "api.example.org", "/"), None);
    assert_eq!(http(&cfg, "a.example.org", "/"), Some("tenant"));
    assert_eq!(http(&cfg, "a.b.example.org", "/"), Some("fallback"));
    assert_eq!(http(&cfg, "example.org", "/"), Some("fallback"));
    assert_eq!(http(&cfg, "other.test", "/"), Some("fallback"));
}

#[test]
fn full_segments_rank_before_priority_and_strip_only_the_match() {
    let mut low = site("low", "*", "/api");
    low.priority = 1;
    let mut high = site("high", "*", "/api");
    high.priority = 2;
    high.strip_prefix = true;
    let deep = site("deep", "*", "/api/v1");
    let cfg = web(vec![low, high, deep]);
    validate(&cfg).unwrap();
    for (path, expected) in [
        ("/api", Some("high")),
        ("/api/", Some("high")),
        ("/api/v1/users", Some("deep")),
        ("/api/v10", Some("high")),
        ("/apix", None),
        ("/", None),
    ] {
        assert_eq!(http(&cfg, "example.org", path), expected, "{path}");
    }
    assert_eq!(rewrite(&cfg.routes[1], "/api"), "/");
    assert_eq!(rewrite(&cfg.routes[1], "/api/v10"), "/v10");
    assert_eq!(rewrite(&cfg.routes[0], "/api/v10"), "/api/v10");
}

#[test]
fn exact_path_wins_ties_without_shadowing_children_or_unmatched_methods() {
    let mut prefix = site("prefix", "*", "/api");
    prefix.priority = 100;
    prefix.methods.push("GET".into());
    let mut exact = site("exact", "*", "/api");
    exact.exact_path = true;
    let mut cfg = web(vec![prefix, exact, site("child", "*", "/api/status")]);
    validate(&cfg).unwrap();
    for _ in 0..2 {
        for (path, expected) in [
            ("/api", Some("exact")),
            ("/api/", Some("prefix")),
            ("/api/user", Some("prefix")),
            ("/api/status", Some("child")),
            ("/apix", None),
        ] {
            assert_eq!(http(&cfg, "test", path), expected);
        }
        cfg.routes.reverse();
    }
    cfg.routes[1].methods.push("POST".into());
    assert_eq!(http(&cfg, "test", "/api"), Some("prefix"));
    cfg.routes[1].methods[0] = "GET".into();
    cfg.routes[1].priority = 100;
    validate(&cfg).unwrap();
    cfg.routes[0].exact_path = true;
    assert!(validate(&cfg).is_err());
}

#[test]
fn canary_is_a_distinct_http_service_with_a_paired_percentage() {
    let mut cfg = web(vec![site("app", "*", "/")]);
    let mut candidate = cfg.services[0].clone();
    candidate.id = "v2".into();
    cfg.services.push(candidate);
    for (service, percent, valid) in [
        ("", 0, true),
        ("v2", 1, true),
        ("v2", 100, true),
        ("", 10, false),
        ("v2", 0, false),
        ("v2", 101, false),
        ("missing", 10, false),
        ("origin", 10, false),
    ] {
        cfg.routes[0].canary_service_id = service.into();
        cfg.routes[0].canary_percent = percent;
        assert_eq!(validate(&cfg).is_ok(), valid, "{service} {percent}");
    }
    cfg.routes[0].canary_service_id = "v2".into();
    for protocol in ["tcp", "udp", "h2c", "https", "http"] {
        cfg.services[1].protocol = protocol.into();
        assert_eq!(
            validate(&cfg).is_ok(),
            matches!(protocol, "http" | "https" | "h2c")
        );
    }
    cfg.routes[0].service_id.clear();
    cfg.routes[0].action = "redirect".into();
    cfg.routes[0].redirect = "/welcome".into();
    assert!(validate(&cfg).is_err());
    cfg.routes[0].canary_service_id.clear();
    cfg.routes[0].canary_percent = 0;
    cfg.routes[0].exact_path = true;
    validate(&cfg).unwrap();
}

#[test]
fn prefix_replacement_keeps_segment_boundaries_and_one_slash() {
    for (prefix, replacement, path, expected) in [
        ("/api", "/v2", "/api", "/v2"),
        ("/api", "/v2", "/api/", "/v2/"),
        ("/api", "/v2", "/api/users", "/v2/users"),
        ("/api", "/v2", "/apix", "/apix"),
        ("/api", "/", "/api", "/"),
        ("/api", "/", "/api/", "/"),
        ("/api", "/", "/api/%E6%9D%BE", "/%E6%9D%BE"),
        ("/", "/v2", "/", "/v2"),
        ("/", "/v2", "/users/", "/v2/users/"),
        ("/", "/", "/users", "/users"),
    ] {
        let mut route = site("rewrite", "*", prefix);
        route.rewrite_prefix = replacement.to_owned();
        validate(&web(vec![route.clone()])).unwrap();
        assert_eq!(rewrite(&route, path), expected, "{prefix} → {replacement}");
    }
}

#[test]
fn rewrite_and_redirect_constraints_are_enforced_on_publish() {
    let mut cfg = web(vec![site("app", "*", "/")]);
    for prefix in [
        "v2", "/v2/", "//v2", "/../", "/v2?x", "/v2#x", "/%2F", "/%61pi",
    ] {
        cfg.routes[0].rewrite_prefix = prefix.to_owned();
        assert!(validate(&cfg).is_err(), "{prefix}");
    }
    cfg.routes[0].rewrite_prefix = "/v2".into();
    cfg.routes[0].strip_prefix = true;
    assert!(validate(&cfg).is_err());
    cfg.routes[0].strip_prefix = false;
    cfg.routes[0].action = "static".into();
    cfg.routes[0].mount = "site".into();
    cfg.routes[0].service_id.clear();
    assert!(validate(&cfg).is_err());
    cfg.routes[0].rewrite_prefix.clear();
    validate(&cfg).unwrap();
    cfg.routes[0].redirect_code = 308;
    assert!(validate(&cfg).is_err());
    cfg.routes[0].mount.clear();
    cfg.routes[0].action = "redirect".into();
    cfg.routes[0].redirect = "/app".into();
    validate(&cfg).unwrap();
    for code in [200, 300, 304, 305, 306, 400] {
        cfg.routes[0].redirect_code = code;
        assert!(validate(&cfg).is_err(), "{code}");
    }
}

#[test]
fn redirect_query_is_a_strict_opt_in_for_valid_local_paths() {
    for input in [json!({}), json!({"redirectKeepQuery":false})] {
        let route: Route = serde_json::from_value(input).unwrap();
        assert!(!route.redirect_keep_query);
        assert!(json!(route).get("redirectKeepQuery").is_none());
    }
    for value in [json!(null), json!("true"), json!(1)] {
        assert!(serde_json::from_value::<Route>(json!({"redirectKeepQuery":value})).is_err());
    }
    let mut cfg = web(vec![site("app", "*", "/api")]);
    cfg.routes[0].redirect_keep_query = true;
    assert!(validate(&cfg).is_err());
    cfg.routes[0].service_id.clear();
    cfg.routes[0].action = "redirect".into();
    for target in [
        "/",
        "/api/",
        "/%E6%9D%BE/%3F%23",
        &format!("/{}", "x".repeat(8191)),
    ] {
        cfg.routes[0].redirect = target.into();
        validate(&cfg).unwrap();
        assert_eq!(json!(cfg.routes[0])["redirectKeepQuery"], true);
    }
    for target in [
        "",
        "relative",
        "http://example.org",
        "https://example.org/api/",
        "//site",
        "/\\site",
        "/a//b",
        "/?",
        "/#fragment",
        "/%2F",
        "/%2e%2e/",
        "/%FF",
        &format!("/{}", "x".repeat(8192)),
    ] {
        cfg.routes[0].redirect = target.into();
        assert!(validate(&cfg).is_err(), "{target}");
    }
}

#[test]
fn service_and_route_notes_are_single_line_unicode_and_bounded() {
    let mut cfg = web(vec![site("app", "*", "/")]);
    let note = "订单".repeat(256);
    cfg.routes[0].note = note.clone();
    cfg.services[0].note = note.clone();
    validate(&cfg).unwrap();
    for invalid in ["注\n释", "注\t释", "注\u{2028}释", &"松".repeat(513)] {
        let mut copy = cfg.clone();
        copy.routes[0].note = invalid.into();
        assert!(validate(&copy).is_err());
        copy.routes[0].note = note.clone();
        copy.services[0].note = invalid.into();
        assert!(validate(&copy).is_err());
    }
}

#[test]
fn llm_metrics_require_an_http_service_and_valid_service_networks() {
    let mut cfg = web(vec![]);
    cfg.services[0].llm = true;
    for protocol in ["http", "https", "h2c", "tcp", "udp"] {
        cfg.services[0].protocol = protocol.to_owned();
        assert_eq!(
            validate(&cfg).is_ok(),
            matches!(protocol, "http" | "https" | "h2c")
        );
    }
    cfg.services[0].llm = false;
    validate(&cfg).unwrap();
    cfg.services[0].deny_ips.push("invalid".into());
    assert!(validate(&cfg).is_err());
}

#[test]
fn conditions_are_conjunctive_and_more_specific_than_priority() {
    let mut plain = site("plain", "*", "/");
    plain.priority = 100;
    let mut scoped = site("scoped", "*", "/");
    scoped.methods.push("POST".into());
    scoped.headers.insert("X-Plan".into(), "Gold".into());
    scoped.query.insert("lang".into(), "zh".into());
    let cfg = web(vec![plain, scoped]);
    validate(&cfg).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("x-plan", "Gold".parse().unwrap());
    let choose = |method: &str, h: &HeaderMap, query: &str| {
        select(&cfg, "web", "example.org", "/", method, h, query)
            .unwrap()
            .id
            .as_str()
    };
    assert_eq!(choose("POST", &headers, "lang=zh"), "scoped");
    assert_eq!(choose("GET", &headers, "lang=zh"), "plain");
    assert_eq!(choose("POST", &headers, "lang=zh&lang=en"), "plain");
    assert_eq!(choose("POST", &headers, ""), "plain");
    headers.append("x-plan", "Gold".parse().unwrap());
    assert_eq!(choose("POST", &headers, "lang=zh"), "plain");
    headers.insert("x-plan", "gold".parse().unwrap());
    assert_eq!(choose("POST", &headers, "lang=zh"), "plain");
}

#[test]
fn query_pairs_keep_url_decoding_and_reject_repeated_decoded_keys() {
    for input in [
        "x+y=a%26b%3Dc",
        "&&x%20y=a%26b=c&&",
        "first=1&x+y=a%26b=c",
        "x%20y=a%26b=c&other=1&other=2",
    ] {
        let parsed = super::parse_query(input);
        assert!(parsed.matches("x y", "a&b=c"), "{input}");
        assert!(!parsed.matches("x+y", "a&b=c"), "{input}");
    }
    for input in ["", "&&", "a=1&a=1", "a=1&b=2&%61=1", "%61=1&a=2&a=1"] {
        assert!(!super::parse_query(input).matches("a", "1"), "{input}");
    }
    assert!(super::parse_query("flag").matches("flag", ""));
    assert!(super::parse_query("flag=&other").matches("flag", ""));
}

#[test]
fn equivalent_overlapping_conditions_block_publish_but_disjoint_methods_are_ok() {
    let mut get = site("read", "*", "/");
    get.methods = vec!["GET".into()];
    let mut post = site("write", "*", "/");
    post.methods = vec!["POST".into()];
    let mut cfg = web(vec![get, post]);
    validate(&cfg).unwrap();
    cfg.routes[1].methods = vec!["GET".into()];
    assert!(validate(&cfg).is_err());
    cfg.routes[1].methods.clear();
    cfg.routes[0].methods.clear();
    assert!(validate(&cfg).is_err());
}

#[test]
fn paths_decode_unreserved_preserve_utf8_and_reject_ambiguity() {
    assert_eq!(normalize_path("/%61pi/%7Euser").unwrap(), "/api/~user");
    assert_eq!(normalize_path("/%E6%9D%BE").unwrap(), "/%E6%9D%BE");
    assert_eq!(normalize_path("/api/").unwrap(), "/api/");
    for path in [
        "",
        "relative",
        "/../",
        "/api/.",
        "/x/%2e%2e",
        "/x%2Fy",
        "/x%5cy",
        "/x%00",
        "/x//y",
        "/x\\y",
        "/x%",
        "/x%GG",
        "/x%252Fy",
    ] {
        assert!(normalize_path(path).is_err(), "{path}");
    }
}

#[test]
fn unescaped_paths_borrow_the_original_and_preserve_error_precedence() {
    let check = |path: &str| {
        let expected = if !path.starts_with('/') || path.len() > 16_384 {
            Some("路径必须以 / 开头且不超过 16384 字节")
        } else if !path.is_ascii()
            || path.bytes().any(|b| b <= 32 || b == 127)
            || path.contains(['?', '#', '\\'])
            || path.contains("//")
        {
            Some("路径包含非法字符或重复分隔符")
        } else if path.split('/').any(|part| matches!(part, "." | "..")) {
            Some("路径不能包含 . 或 .. 段")
        } else {
            None
        };
        match normalize_path(path) {
            Ok(std::borrow::Cow::Borrowed(value)) => {
                assert_eq!(expected, None, "{path:?}");
                assert!(std::ptr::eq(value, path));
            }
            Ok(std::borrow::Cow::Owned(_)) => panic!("unexpected path allocation: {path:?}"),
            Err(error) => assert_eq!(expected, Some(error.to_string().as_str()), "{path:?}"),
        }
    };
    let parts = [
        "",
        "a",
        ".",
        "..",
        "...",
        ".well-known",
        "a.b",
        "..b",
        "松",
        "?",
    ];
    for a in parts {
        for b in parts {
            for c in parts {
                check(&format!("/{a}/{b}/{c}"));
            }
        }
    }
    for byte in 0_u8..=127 {
        if byte != b'%' {
            check(&format!("/v/{}x", char::from(byte)));
        }
    }
    check("/");
    check("/.");
    check("/..");
    check("/a/.");
    check("/..//");
    check("relative");
    check(&format!("/{}", "x".repeat(16_383)));
    check(&format!("/{}", "x".repeat(16_384)));
}

#[test]
fn encoded_paths_check_raw_then_percent_then_unicode_then_dot_segments() {
    for (path, error) in [
        ("/./%GG//", "路径包含非法字符或重复分隔符"),
        ("/%GG/松", "路径包含非法字符或重复分隔符"),
        ("/../%GG", "路径百分号编码无效"),
        ("/../%ff/%", "路径百分号编码无效"),
        ("/./%2f", "拒绝含编码分隔符、控制符或重复编码的路径"),
        ("/../%ff", "路径编码必须为合法 UTF-8"),
        ("/./%61", "路径不能包含 . 或 .. 段"),
        ("/%2e.", "路径不能包含 . 或 .. 段"),
        ("/.%2E/x", "路径不能包含 . 或 .. 段"),
    ] {
        assert_eq!(
            normalize_path(path).unwrap_err().to_string(),
            error,
            "{path}"
        );
    }
    assert_eq!(normalize_path("/%2eenv/%3f%23").unwrap(), "/.env/%3F%23");
}

#[test]
fn empty_configuration_is_valid_but_broken_references_are_not() {
    validate(&Config::default()).unwrap();
    let valid = web(vec![site("orders", "*", "/")]);
    for key in ["listenerId", "serviceId", "policyIds"] {
        let mut data = serde_json::to_value(&valid).unwrap();
        data["routes"][0][key] = if key == "policyIds" {
            json!(["missing"])
        } else {
            json!("missing")
        };
        assert!(
            validate(&serde_json::from_value(data).unwrap()).is_err(),
            "{key}"
        );
    }
    let mut cfg = valid.clone();
    cfg.services[0].protocol = "tcp".into();
    assert!(validate(&cfg).is_err());
    let mut cfg = valid;
    cfg.services.push(cfg.services[0].clone());
    assert!(validate(&cfg).is_err());
}

#[test]
fn static_mount_and_certificate_files_stay_relative_to_managed_roots() {
    let mut cfg: Config = serde_json::from_value(json!({
        "listeners":[{"id":"https","protocol":"https","bind":"127.0.0.1","port":8443,
                      "certificateIds":["cert"]}],
        "routes":[{"id":"assets","listenerId":"https","host":"example.org","pathPrefix":"/",
                   "action":"static","mount":"site"}],
        "certificates":[{"id":"cert","certFile":"chain.pem","keyFile":"key.pem"}]
    }))
    .unwrap();
    validate(&cfg).unwrap();
    for invalid in ["/absolute", "../other", "dir/../name"] {
        let mut broken = cfg.clone();
        broken.routes[0].mount = invalid.into();
        assert!(validate(&broken).is_err());
        let mut broken = cfg.clone();
        broken.certificates[0].key_file = invalid.into();
        assert!(validate(&broken).is_err());
    }
    cfg.certificates.clear();
    assert!(validate(&cfg).is_err());
    cfg.listeners[0].certificate_ids.clear();
    assert!(validate(&cfg).is_err());
}

#[test]
fn tcp_and_udp_share_numeric_ports_tls_routes_by_sni() {
    let mut cfg: Config = serde_json::from_value(json!({
        "listeners":[
            {"id":"tcp","protocol":"tcp","bind":"127.0.0.1","port":9000},
            {"id":"udp","protocol":"udp","bind":"127.0.0.1","port":9000},
            {"id":"tls","protocol":"tls","bind":"127.0.0.1","port":9443}
        ],
        "services":[
            {"id":"stream","protocol":"tcp","endpoints":[{"host":"localhost","port":9200}]},
            {"id":"datagrams","protocol":"udp","endpoints":[{"host":"localhost","port":9100}]}
        ],
        "routes":[
            {"id":"t","listenerId":"tcp","action":"proxy","serviceId":"stream"},
            {"id":"u","listenerId":"udp","action":"proxy","serviceId":"datagrams"},
            {"id":"s","listenerId":"tls","action":"proxy","host":"*.example.org","serviceId":"stream"},
            {"id":"x","listenerId":"tls","action":"proxy","host":"x.example.org","serviceId":"stream"}
        ]
    })).unwrap();
    validate(&cfg).unwrap();
    for i in 0..3 {
        let mut broken = cfg.clone();
        broken.routes[i].exact_path = true;
        assert!(validate(&broken).is_err());
        broken.routes[i].exact_path = false;
        broken.routes[i].canary_service_id = "web".into();
        broken.routes[i].canary_percent = 10;
        assert!(validate(&broken).is_err());
    }
    for (listener, host, expected) in [
        ("tcp", "", Some("t")),
        ("udp", "", Some("u")),
        ("tls", "a.example.org", Some("s")),
        ("tls", "x.example.org", Some("x")),
        ("tls", "other.test", None),
    ] {
        let route = select(&cfg, listener, host, "", "", &HeaderMap::new(), "");
        assert_eq!(route.map(|r| r.id.as_str()), expected);
    }
    let mut broken = cfg.clone();
    broken.routes[1].service_id = "stream".into();
    assert!(validate(&broken).is_err());
    let mut broken = cfg.clone();
    broken.routes[0].methods.push("GET".into());
    assert!(validate(&broken).is_err());
    let mut broken = cfg.clone();
    broken.routes[0].rewrite_prefix = "/internal".into();
    assert!(validate(&broken).is_err());
    cfg.listeners[2].port = 9000;
    assert!(validate(&cfg).is_err());
}

#[test]
fn preflight_uses_only_a_cors_routes_declared_method() {
    let mut endpoint = site("endpoint", "*", "/");
    endpoint.methods.push("PUT".into());
    endpoint.policy_ids.push("browser".into());
    let mut cfg = web(vec![endpoint]);
    cfg.policies.push(crate::model::Policy {
        id: "browser".into(),
        cors_origin: "https://app.example.org".into(),
        ..Default::default()
    });
    validate(&cfg).unwrap();
    let mut headers = HeaderMap::new();
    headers.insert("origin", "https://app.example.org".parse().unwrap());
    headers.insert("access-control-request-method", "PUT".parse().unwrap());
    let matches = |c: &Config, h: &HeaderMap| {
        select(c, "web", "example.org", "/", "OPTIONS", h, "").is_some()
    };
    assert!(matches(&cfg, &headers));
    cfg.policies[0].cors_origin.clear();
    cfg.policies[0].cors_origins = vec!["https://app.example.org".into()];
    assert!(matches(&cfg, &headers));
    headers.insert("access-control-request-method", "DELETE".parse().unwrap());
    assert!(!matches(&cfg, &headers));
    headers.insert("access-control-request-method", "PUT".parse().unwrap());
    cfg.routes[0].policy_ids.clear();
    assert!(!matches(&cfg, &headers));
}

#[test]
fn one_named_site_keeps_listener_and_host_precedence_for_condition_misses() {
    use axum::{body::Body, extract::Request};

    for (configured, requested) in [
        ("Service.example.org", "SERVICE.Example.org."),
        ("[2001:db8::a]", "[2001:DB8::A]"),
        ("2001:db8::a", "[2001:db8::a]"),
    ] {
        let mut exact = site("exact", configured, "/private");
        exact.methods.push("POST".into());
        let mut internal = site("internal", "*", "/");
        internal.listener_id = "internal".into();
        let mut cfg = web(vec![site("fallback", "*", "/"), exact, internal]);
        let mut listener = cfg.listeners[0].clone();
        listener.id = "internal".into();
        listener.port += 1;
        cfg.listeners.push(listener);
        validate(&cfg).unwrap();
        let index = crate::index::Index::new(&cfg);
        for (listener, host, path, method, expected) in [
            ("web", requested, "/private", "POST", Some("exact")),
            ("web", requested, "/private", "GET", None),
            ("web", requested, "/other", "POST", None),
            ("web", "other.test", "/private", "GET", Some("fallback")),
            ("internal", requested, "/private", "GET", Some("internal")),
            ("missing", requested, "/private", "POST", None),
        ] {
            let req = Request::builder()
                .method(method)
                .uri(path)
                .body(Body::empty())
                .unwrap();
            let indexed = index.find(&cfg, listener, host, path, &req);
            assert_eq!(indexed.map(|r| r.id.as_str()), expected, "{host} {path}");
            assert_eq!(
                indexed,
                select(&cfg, listener, host, path, method, req.headers(), "")
            );
        }
    }
}

#[test]
fn indexed_preflight_and_offline_scoring_agree_across_revisions_and_bucket_sizes() {
    use crate::model::Policy;
    use axum::{body::Body, extract::Request, http::header};

    let mut browser = site("browser", "api.example.org", "/api");
    browser.policy_ids = vec!["common".into(), "cors".into()];
    browser.methods.push("PUT".into());
    browser.headers.insert("x-tier".into(), "gold".into());
    browser.query.insert("lang".into(), "zh".into());
    let mut exact = site("options", "api.example.org", "/api/items");
    exact.exact_path = true;
    exact.methods.push("OPTIONS".into());
    let mut cfg = web(vec![site("fallback", "*", "/"), browser, exact]);
    cfg.policies = vec![
        Policy {
            id: "common".into(),
            ..Default::default()
        },
        Policy {
            id: "cors".into(),
            ..Default::default()
        },
    ];
    let request = |method: &str, uri: &str| {
        Request::builder()
            .method(method)
            .uri(uri)
            .header("origin", "https://app.example.org")
            .header("access-control-request-method", "PUT")
            .header("x-tier", "gold")
            .body(Body::empty())
            .unwrap()
    };
    let path = "/api/items?lang=%7Ah";
    let deep = format!("/api/{}items?lang=zh", "child/".repeat(65));
    for count in [2, 31, 32, 65] {
        while cfg.routes.len() <= count {
            let n = cfg.routes.len();
            cfg.routes.push(site(
                &format!("extra-{n}"),
                "api.example.org",
                &format!("/extra/{n}"),
            ));
        }
        for mode in ["single", "multiple", "disabled"] {
            let cors = &mut cfg.policies[1];
            cors.cors_origin.clear();
            cors.cors_origins.clear();
            match mode {
                "single" => cors.cors_origin = "https://app.example.org".into(),
                "multiple" => cors.cors_origins.push("https://app.example.org".into()),
                _ => {}
            }
            validate(&cfg).unwrap();
            crate::policy::validate(&cfg).unwrap();
            let index = crate::index::Index::new(&cfg);
            let check = |req: Request, expected: Option<&str>| {
                let host = "Api.example.org.";
                let path = req.uri().path();
                let indexed = index.find(&cfg, "web", host, path, &req);
                let reference = select(
                    &cfg,
                    "web",
                    host,
                    path,
                    req.method().as_str(),
                    req.headers(),
                    req.uri().query().unwrap_or_default(),
                );
                assert_eq!(indexed, reference, "{mode} {count} {path}");
                assert_eq!(
                    indexed.map(|r| r.id.as_str()),
                    expected,
                    "{mode} {count} {path}"
                );
            };
            let enabled = mode != "disabled";
            check(
                request("OPTIONS", path),
                Some(if enabled { "browser" } else { "options" }),
            );
            check(request("OPTIONS", &deep), enabled.then_some("browser"));
            check(request("PUT", path), Some("browser"));
            check(request("GET", path), None);
            check(
                request("OPTIONS", "/api/items?lang=zh&lang=zh"),
                Some("options"),
            );
            let mut duplicate = request("OPTIONS", path);
            duplicate
                .headers_mut()
                .append("x-tier", "gold".parse().unwrap());
            check(duplicate, Some("options"));
            for missing in [header::ORIGIN, header::ACCESS_CONTROL_REQUEST_METHOD] {
                let mut plain = request("OPTIONS", path);
                plain.headers_mut().remove(missing);
                check(plain, Some("options"));
            }
        }
    }
}

#[test]
fn documented_mixed_site_passes_validation() {
    let cfg: Config = serde_json::from_str(include_str!("../../examples/mixed-site.json")).unwrap();
    validate(&cfg).unwrap();
    assert_eq!(http(&cfg, "demo.example.com", "/api/orders"), Some("api"));
    assert_eq!(
        http(&cfg, "demo.example.com", "/assets/main.css"),
        Some("assets")
    );
    assert_eq!(http(&cfg, "demo.example.com", "/apix"), Some("site"));
}

#[test]
fn ai_mount_and_alias_selection_are_separate() {
    let cfg: crate::model::Config =
        serde_json::from_str(include_str!("../../examples/ai-loopback.json")).unwrap();
    validate(&cfg).unwrap();
    let route = &cfg.routes[0];
    assert_eq!(route.action, "ai");
    let result = super::simulate(serde_json::json!({
        "config":cfg,"listenerId":route.listener_id, "host":"127.0.0.1",
        "path":"/ai/v1/chat/completions", "method":"POST"
    }))
    .unwrap();
    assert_eq!(result["action"], "ai");
    assert_eq!(result["target"], route.id);
    assert_eq!(result["path"], "/v1/chat/completions");
    let mut invalid = cfg;
    invalid.routes[0].exact_path = true;
    assert!(validate(&invalid).is_err());
    invalid.routes[0].exact_path = false;
    invalid.routes[0].strip_prefix = true;
    assert!(validate(&invalid).is_err());
    invalid.routes[0].strip_prefix = false;
    invalid.routes[0].policy_ids.clear();
    assert!(validate(&invalid).is_err());
}
