use super::*;
use serde_json::{from_str, from_value, json, to_value};

#[test]
fn optional_host_header_preserves_existing_service_serialization() {
    for preserve in [false, true] {
        let service: Service = from_value(json!({"preserveHost":preserve})).unwrap();
        assert_eq!(service.host_header, None);
        let encoded = to_value(service).unwrap();
        assert_eq!(encoded["preserveHost"], preserve);
        assert!(encoded.get("hostHeader").is_none());
    }
    for header in [
        json!({"mode":"requestName"}),
        json!({"mode":"requestAuthority"}),
        json!({"mode":"fixed","value":"Origin.test:8443"}),
    ] {
        let service: Service = from_value(json!({"hostHeader":header})).unwrap();
        assert!(!service.preserve_host);
        let encoded = to_value(&service).unwrap();
        assert_eq!(encoded["hostHeader"], header);
        assert_eq!(from_value::<Service>(encoded).unwrap(), service);
    }
}

#[test]
fn host_header_requires_one_named_mode_and_only_its_fields() {
    for value in [
        json!(null),
        json!({}),
        json!("requestName"),
        json!(["requestName"]),
        json!(["fixed", "origin.test"]),
        json!({"mode":0}),
        json!({"mode":"requestname"}),
        json!({"mode":"requestName","value":null}),
        json!({"mode":"requestName","value":"origin.test"}),
        json!({"mode":"requestName","extra":true}),
        json!({"mode":"requestauthority"}),
        json!({"mode":"requestAuthority","value":null}),
        json!({"mode":"requestAuthority","value":"origin.test"}),
        json!({"mode":"requestAuthority","extra":true}),
        json!({"mode":"fixed"}),
        json!({"mode":"fixed","value":null}),
        json!({"mode":"fixed","value":123}),
        json!({"mode":"fixed","value":"origin.test","extra":true}),
    ] {
        assert!(
            from_value::<Service>(json!({"hostHeader":value})).is_err(),
            "{value}"
        );
    }
    for duplicate in [
        r#"{"hostHeader":{"mode":"requestName"},"hostHeader":{"mode":"requestName"}}"#,
        r#"{"hostHeader":{"mode":"requestName","mode":"requestName"}}"#,
        r#"{"hostHeader":{"mode":"fixed","value":"a","value":"b"}}"#,
    ] {
        assert!(from_str::<Service>(duplicate).is_err(), "{duplicate}");
    }
}

#[test]
fn business_host_is_independent_of_probe_and_tls_names() {
    let mut service: Service = from_value(json!({
        "id":"app","endpoints":[{"host":"127.0.0.1","port":8443}]
    }))
    .unwrap();
    for header in [
        HostHeader::RequestName {},
        HostHeader::RequestAuthority {},
        HostHeader::Fixed {
            value: "origin.test:9443".into(),
        },
    ] {
        service.host_header = Some(Box::new(header));
        for protocol in ["tcp", "udp", "http", "https", "h2c"] {
            service.protocol = protocol.into();
            let web = !matches!(protocol, "tcp" | "udp");
            assert_eq!(check_service(&service).is_ok(), web, "{protocol}");
            service.preserve_host = true;
            assert!(check_service(&service).is_err());
            service.preserve_host = false;
        }
        let mut probed = service.clone();
        probed.protocol = "https".into();
        probed.llm = true;
        probed.server_name = "cert.test".into();
        probed.health_path = "/ready".into();
        probed.health_host = "status.test".into();
        check_service(&probed).unwrap();
    }
}

#[test]
fn request_authority_accepts_one_root_dot_and_an_explicit_decimal_port() {
    let valid = |s: &str| {
        s.parse::<http::uri::Authority>()
            .is_ok_and(|a| valid_request_authority(&a))
    };
    for input in [
        "Shop.Example.",
        "Shop.Example.:00080",
        "service_a:1",
        "127.0.0.1:65535",
        "[2001:DB8::1]",
        "[2001:DB8::1]:00443",
    ] {
        assert!(valid(input), "{input}");
    }
    let label = "a".repeat(63);
    let maximum = format!("{label}.{label}.{label}.{}.", "a".repeat(61));
    assert_eq!(maximum.len(), 254);
    assert!(valid(&format!("{maximum}:65535")));
    assert!(!valid(&format!("{maximum}:065535")));
    assert!(!valid_fixed_host("Shop.Example.:80"));
    assert!(parse_health_host("Shop.Example.:80").is_none());
    for input in [
        "",
        ".",
        "a..",
        ".example",
        "-a.test",
        "a-.test",
        "aa..test",
        "user@shop.test",
        "a.test,b.test",
        "a.test:",
        "a.test:+80",
        "a.test:0",
        "a.test:65536",
        "a.test:08x",
        "a.test/path",
        "[not-an-ip]",
        "[::1]tail:80",
        "[::1]:",
        "[::1]:65536",
    ] {
        assert!(!valid(input), "{input}");
    }
    assert!(!valid(&format!("{label}b.example")));
}

#[test]
fn fixed_host_is_one_literal_authority_with_an_optional_decimal_port() {
    let mut service: Service = from_value(json!({
        "id":"app","protocol":"http","endpoints":[{"host":"127.0.0.1","port":8080}]
    }))
    .unwrap();
    let mut valid = |value: &str| {
        service.host_header = Some(Box::new(HostHeader::Fixed {
            value: value.into(),
        }));
        check_service(&service).is_ok()
    };
    let maximum = format!("{}b:65535", "a.".repeat(126));
    for value in [
        "app_web",
        "Origin.test:000080",
        "127.0.0.1:1",
        "[::1]",
        "[2001:db8::1]:443",
        &maximum,
    ] {
        assert!(valid(value), "{value:?}");
    }
    for value in [
        "",
        "user@site",
        "bad host",
        "site.",
        "site:",
        "site:0",
        "site:+80",
        "site:65536",
        "[::1]junk:80",
        "::1",
        "[bad]",
        "https://site",
        "site/index",
        "*.test",
        "$host",
        "site\r\n",
        &"a".repeat(64),
        &maximum.replace(":65535", ":065535"),
    ] {
        assert!(!valid(value), "{value:?}");
    }
}
