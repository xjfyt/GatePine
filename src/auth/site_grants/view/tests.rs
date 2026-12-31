use super::*;
use crate::{
    index::Index,
    model::{Certificate, Config, Listener, Route},
    tls,
};
use chrono::{Duration, TimeZone};
use rcgen::{BasicConstraints, CertificateParams, IsCa, Issuer, KeyPair, date_time_ymd};
use std::{path::Path, sync::Arc};
use tempfile::tempdir;

fn listener(id: &str, protocol: &str, port: u16) -> Listener {
    Listener {
        id: id.into(),
        protocol: protocol.into(),
        port,
        bind: "192.0.2.1".into(),
        ..Default::default()
    }
}

fn rule(listener_id: &str, host: &str, action: &str) -> Route {
    Route {
        id: format!("private-{listener_id}-{action}"),
        listener_id: listener_id.into(),
        host: host.into(),
        action: action.into(),
        service_id: "sensitive-upstream".into(),
        path_prefix: "/internal".into(),
        note: "not for the visitor".into(),
        ..Default::default()
    }
}

fn snapshot(cfg: Config, root: &Path) -> Snapshot {
    Snapshot {
        ready: true,
        index: Index::new(&cfg),
        revision: 77,
        tls: tls::build(&cfg, root).unwrap(),
        config: Arc::new(cfg),
    }
}

fn when(year: i32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(year, 1, 1, 0, 0, 0).single().unwrap()
}

#[test]
fn an_exact_host_has_only_the_authorized_fields_and_counts() {
    let mut proxy = rule("web", "Shop.Example.org", "proxy");
    proxy.canary_service_id = "internal-canary".into();
    proxy.canary_percent = 100;
    proxy.exact_path = true;
    let cfg = Config {
        listeners: vec![listener("web", "http", 80), listener("other", "http", 81)],
        routes: vec![
            proxy,
            rule("web", "SHOP.EXAMPLE.ORG", "static"),
            rule("web", "shop.example.org", "redirect"),
            rule("web", "shop.example.org", "aggregate"),
            rule("web", "*.example.org", "ai"),
            rule("web", "*", "proxy"),
            rule("web", "elsewhere.example.org", "ai"),
            rule("other", "shop.example.org", "ai"),
        ],
        ..Default::default()
    };
    let published = snapshot(cfg, tempdir().unwrap().path());
    let config = Arc::downgrade(&published.config);
    let site = project(&published, "web", "SHOP.example.ORG.").unwrap();
    assert_eq!(site.host(), "shop.example.org");
    assert!(project(&published, "web", "unconfigured.example.org").is_none());
    assert!(project(&published, "other", "shop.example.org").is_none());
    assert!(project(&published, "WEB", "shop.example.org").is_none());
    assert!(project(&published, "web", "shop.example.org..").is_none());
    drop(published);
    assert!(config.upgrade().is_none());
    // Compare the entire object. Extra fields, including IDs, are a regression.
    assert_eq!(
        site.present(when(2030)),
        json!({
            "host": "shop.example.org",
            "protocol": "http",
            "port": 80,
            "routes": {
                "total": 4, "proxy": 1, "static": 1, "redirect": 1, "aggregate": 1,
                "exactPath": 1, "canary": 1
            },
            "certificate": null,
            "checkedAt": "2030-01-01T00:00:00.000Z"
        })
    );
}

#[test]
fn reject_ai_mixed_sites_non_web_listeners_and_inactive_snapshots() {
    let cfg = Config {
        listeners: vec![
            listener("plain", "http", 8080),
            listener("tcp", "tcp", 8081),
            listener("udp", "udp", 8082),
            listener("passthrough", "tls", 8083),
        ],
        routes: vec![
            rule("plain", "app.example.org", "static"),
            rule("plain", "APP.EXAMPLE.ORG", "ai"),
            rule("plain", "localhost", "proxy"),
            rule("plain", "new.example.org", "unreviewed"),
            rule("tcp", "localhost", "proxy"),
            rule("udp", "localhost", "proxy"),
            rule("passthrough", "localhost", "proxy"),
        ],
        ..Default::default()
    };
    let mut s = snapshot(cfg, tempdir().unwrap().path());
    assert!(project(&s, "plain", "app.example.org.").is_none());
    assert!(project(&s, "plain", "new.example.org").is_none());
    for id in ["", "missing", "tcp", "udp", "passthrough"] {
        assert!(project(&s, id, "localhost").is_none(), "{id}");
    }
    assert!(project(&s, "plain", "localhost").is_some());
    s.ready = false;
    assert!(project(&s, "plain", "localhost").is_none());
}

#[test]
fn name_input_is_dns_only_and_normalizes_exactly_one_root_dot() {
    for invalid in [
        "",
        ".",
        "*",
        "*.example.org",
        "x..example.org",
        "x.example.org..",
        "_tcp.example.org",
        "bad-.example.org",
        "-bad.example.org",
        "host.example.org:443",
        "https://host.example.org",
        " name",
        "name ",
        "127.0.0.1",
        "127.0.0.1.",
        "127.1",
        "::1",
        "[::1]",
        "0x7f000001",
        "user@host",
        "中文.example.org",
    ] {
        assert!(exact_dns(invalid).is_none(), "{invalid}");
    }
    let label = "z".repeat(63);
    let longest = format!("{label}.{label}.{label}.{}", "a".repeat(61));
    assert_eq!(longest.len(), 253);
    assert_eq!(exact_dns(&format!("{longest}.")), Some(longest.as_str()));
    assert!(exact_dns(&format!("{longest}a")).is_none());
    assert!(exact_dns(&format!("{label}a.local")).is_none());
    assert_eq!(exact_dns("7.shop."), Some("7.shop"));
}

// Use a shorter issuer lifetime than the leaf's to prove the reported bounds
// are the same chain intersection used at handshake time.
fn certificate(root: &Path, id: &str, host: &str, until: i32) -> Certificate {
    let mut authority = CertificateParams::new(Vec::new()).unwrap();
    authority.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    authority.not_before = date_time_ymd(2001, 1, 1);
    authority.not_after = date_time_ymd(until, 1, 1);
    let ca_key = KeyPair::generate().unwrap();
    let ca = authority.self_signed(&ca_key).unwrap();
    let issuer = Issuer::new(authority, ca_key);
    let key = KeyPair::generate().unwrap();
    let cert = CertificateParams::new(vec![host.to_owned()])
        .unwrap()
        .signed_by(&key, &issuer)
        .unwrap();
    tls::import(
        root,
        json!({"id":id, "certPem": cert.pem() + &ca.pem(), "keyPem": key.serialize_pem()}),
    )
    .unwrap()
}

#[test]
fn current_sni_resolution_is_listener_local_and_independent_of_disk_and_read_time() {
    let root = tempdir().unwrap();
    let host = "login.example.org";
    let mut first = listener("front", "https", 443);
    first.certificate_ids = vec!["wild".into(), "specific".into()];
    let mut second = listener("alternate", "https", 8443);
    second.certificate_ids = vec!["peer".into()];
    let cfg = Config {
        listeners: vec![first, second, listener("plain", "http", 8080)],
        certificates: vec![
            certificate(root.path(), "wild", "*.example.org", 2091),
            certificate(root.path(), "specific", host, 2092),
            certificate(root.path(), "peer", host, 2093),
        ],
        routes: vec![
            rule("front", host, "proxy"),
            rule("front", "help.example.org", "static"),
            rule("alternate", host, "redirect"),
            rule("plain", host, "aggregate"),
        ],
        ..Default::default()
    };
    let s = snapshot(cfg, root.path());
    root.close().unwrap();
    let site = project(&s, "front", "LOGIN.example.org.").unwrap();
    let help = project(&s, "front", "help.example.org").unwrap();
    let other = project(&s, "alternate", host).unwrap();
    let http = project(&s, "plain", host).unwrap();
    assert!(project(&s, "alternate", "help.example.org").is_none());
    assert!(
        s.tls
            .certificate_times("alternate", "unknown.example.org")
            .is_none()
    );
    assert!(
        s.tls
            .certificate_times("front", "deep.help.example.org")
            .is_none()
    );
    drop(s);
    let now = when(2030);
    assert_eq!(
        site.present(now),
        json!({
            "host":host, "protocol":"https", "port":443,
            "routes":{
                "total":1, "proxy":1, "static":0, "redirect":0, "aggregate":0,
                "exactPath":0, "canary":0
            },
            "certificate":{
                "notBefore":"2001-01-01T00:00:00.000Z",
                "notAfter":"2092-01-01T00:00:00.000Z",
                "validNow":true
            },
            "checkedAt":"2030-01-01T00:00:00.000Z"
        })
    );
    assert_eq!(
        help.present(now)["certificate"]["notAfter"],
        "2091-01-01T00:00:00.000Z"
    );
    let peer = other.present(now);
    assert_eq!(peer["port"], 8443);
    assert_eq!(peer["routes"]["redirect"], 1);
    assert_eq!(peer["certificate"]["notAfter"], "2093-01-01T00:00:00.000Z");
    assert_eq!(http.present(now)["certificate"], Value::Null);
    assert_eq!(http.present(now)["routes"]["aggregate"], 1);
    let tick = Duration::milliseconds(1);
    for (at, valid) in [
        (when(2001) - tick, false),
        (when(2001), true),
        (when(2092) - tick, true),
        (when(2092), false),
    ] {
        let value = site.present(at);
        assert_eq!(value["certificate"]["validNow"], valid);
        assert_eq!(
            value["checkedAt"],
            at.to_rfc3339_opts(SecondsFormat::Millis, true)
        );
    }
}
