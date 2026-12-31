use super::{Aggregate, Config, Route, Service, check_admin_port};
use crate::model::{AggregateSource, PluginBinding};
use crate::routing::validate;
use serde_json::{Value, from_str, from_value, json, to_value};

fn draft() -> Value {
    json!({
        "listeners":[{"id":"web","bind":"127.0.0.1","port":8000,"protocol":"http"}],
        "services":[
            {"id":"shop","protocol":"http","aggregatePaths":["/","/more"],
             "endpoints":[{"host":"127.0.0.1","port":9000}]},
            {"id":"news","protocol":"https","serverName":"news.example.org",
             "aggregatePaths":["/","/detail"],"endpoints":[{"host":"::1","port":9001}]}
        ],
        "policies":[
            {"id":"read","apiKeyEnv":"GATEPINE_KEY_SHOP"},
            {"id":"cors","corsOrigin":"https://shop.example.org",
             "responseHeaders":{"X-Site":"shop"},"removeResponseHeaders":["x-powered-by"]}
        ],
        "routes":[{
            "id":"home","listenerId":"web","host":"shop.example.org",
            "pathPrefix":"/","exactPath":true,"methods":["GET"],"requestId":true,
            "action":"aggregate","policyIds":["read","cors"],
            "aggregate":{"sources":[
                {"name":"shop","serviceId":"shop","path":"/"},
                {"name":"news","serviceId":"news","path":"/","required":false}
            ]}
        }]
    })
}

fn valid(value: &Value) -> bool {
    let cfg: Config = from_value(value.clone()).unwrap();
    validate(&cfg)
        .and_then(|_| crate::policy::validate(&cfg))
        .is_ok()
}

#[test]
fn defaults_round_trip_and_old_configs_stay_unchanged() {
    for old in [json!({}), json!({"aggregatePaths":[]})] {
        let service: Service = from_value(old).unwrap();
        assert!(to_value(service).unwrap().get("aggregatePaths").is_none());
    }
    let route: Route = from_value(json!({})).unwrap();
    assert!(to_value(route).unwrap().get("aggregate").is_none());
    let cfg: Config = from_value(draft()).unwrap();
    let encoded = to_value(&cfg).unwrap();
    let aggregate = &encoded["routes"][0]["aggregate"];
    assert_eq!(Aggregate::default().timeout_ms, 1000);
    assert!(AggregateSource::default().required);
    assert_eq!(aggregate["timeoutMs"], 1000);
    assert_eq!(aggregate["sources"][0]["required"], true);
    assert_eq!(aggregate["sources"][1]["required"], false);
    assert_eq!(from_value::<Config>(encoded).unwrap(), cfg);
    assert!(valid(&draft()));
}

#[test]
fn declarations_require_named_fields_and_reject_duplicates() {
    for invalid in [
        json!(null),
        json!({}),
        json!([1000, []]),
        json!({"sources":[],"unexpected":true}),
        json!({"sources":[],"timeoutMs":null}),
        json!({"sources":[["shop","shop","/",true]]}),
        json!({"sources":[{"name":"shop","serviceId":"shop"}]}),
        json!({"sources":[{"name":"shop","serviceId":"shop","path":"/","required":null}]}),
        json!({"sources":[{"name":"shop","serviceId":"shop","path":"/","host":"x"}]}),
    ] {
        assert!(
            from_value::<Route>(json!({"aggregate":invalid})).is_err(),
            "{invalid}"
        );
    }
    for invalid in [
        r#"{"aggregate":{"sources":[]},"aggregate":{"sources":[]}}"#,
        r#"{"aggregate":{"timeoutMs":100,"timeoutMs":200,"sources":[]}}"#,
        r#"{"aggregate":{"sources":[{"name":"a","name":"b","serviceId":"shop","path":"/"}]}}"#,
    ] {
        assert!(from_str::<Route>(invalid).is_err(), "{invalid}");
    }
    assert!(from_value::<Service>(json!({"aggregatePaths":null})).is_err());
    assert!(from_str::<Service>(r#"{"aggregatePaths":[],"aggregatePaths":[]}"#).is_err());
}

#[test]
fn parent_requires_one_exact_http_get_and_no_other_action() {
    for host in ["localhost", "SHOP.example.org", "192.0.2.3", "::1", "[::1]"] {
        let mut cfg = draft();
        cfg["routes"][0]["host"] = json!(host);
        assert!(valid(&cfg), "{host}");
    }
    for host in [
        "",
        "*",
        "*.example.org",
        "shop.",
        "a:80",
        "[::1]:8000",
        "例子.org",
        "x_y",
    ] {
        let mut cfg = draft();
        cfg["routes"][0]["host"] = json!(host);
        assert!(!valid(&cfg), "{host}");
    }
    for change in [
        json!({"methods":[]}),
        json!({"methods":["get"]}),
        json!({"methods":["HEAD"]}),
        json!({"methods":["GET","POST"]}),
        json!({"methods":["GET","GET"]}),
        json!({"exactPath":false}),
        json!({"query":{"k":"v"}}),
        json!({"headers":{"X-Tag":"v"}}),
        json!({"stripPrefix":true}),
        json!({"rewritePrefix":"/api"}),
        json!({"serviceId":"shop"}),
        json!({"canaryServiceId":"news","canaryPercent":10}),
        json!({"affinity":{"source":"clientIp","sticky":true}}),
        json!({"mount":"files"}),
        json!({"spa":true}),
        json!({"redirect":"/other"}),
        json!({"redirectCode":301}),
        json!({"idleSeconds":1}),
        json!({"action":"proxy","serviceId":"shop"}),
        json!({"action":"static","mount":"files"}),
        json!({"action":"redirect","redirect":"/other"}),
        json!({"action":"ai"}),
    ] {
        let mut cfg = draft();
        cfg["routes"][0]
            .as_object_mut()
            .unwrap()
            .extend(change.as_object().unwrap().clone());
        assert!(!valid(&cfg), "{change}");
    }
    let mut cfg = draft();
    cfg["routes"][0]
        .as_object_mut()
        .unwrap()
        .remove("aggregate");
    assert!(!valid(&cfg));
    for protocol in ["tcp", "udp", "tls", "https"] {
        let mut cfg = draft();
        cfg["listeners"][0]["protocol"] = json!(protocol);
        if protocol == "https" {
            cfg["certificates"] = json!([{"id":"site","keyFile":"site.key","certFile":"site.crt"}]);
            cfg["listeners"][0]["certificateIds"] = json!(["site"]);
        }
        assert_eq!(valid(&cfg), protocol == "https", "{protocol}");
    }
}

#[test]
fn parent_and_each_grant_use_the_same_bounded_path_syntax() {
    for path in ["/", "/v1/.A-0_~.json", &format!("/{}", "x".repeat(255))] {
        let mut cfg = draft();
        cfg["routes"][0]["pathPrefix"] = json!(path);
        cfg["services"][0]["aggregatePaths"][0] = json!(path);
        cfg["routes"][0]["aggregate"]["sources"][0]["path"] = json!(path);
        assert!(valid(&cfg), "{path}");
    }
    for path in [
        "",
        "x",
        "//x",
        "/x/",
        "/x//y",
        "/.",
        "/..",
        "/x/./a",
        "/x/../a",
        "/x?y",
        "/x#f",
        "/%61",
        "/a%2Fb",
        "/a:b",
        "/a b",
        "/a+b",
        "/中文",
        "http://a/",
        &format!("/{}", "x".repeat(256)),
    ] {
        let mut cfg = draft();
        cfg["routes"][0]["pathPrefix"] = json!(path);
        assert!(!valid(&cfg), "parent {path}");
        let mut cfg = draft();
        cfg["services"][0]["aggregatePaths"][1] = json!(path);
        assert!(!valid(&cfg), "grant {path}");
    }
    for count in [16, 17] {
        let mut cfg = draft();
        let paths = cfg["services"][0]["aggregatePaths"].as_array_mut().unwrap();
        paths.extend((2..count).map(|i| json!(format!("/v{i}"))));
        assert_eq!(valid(&cfg), count == 16);
    }
}

#[test]
fn all_sources_need_explicit_distinct_grants_and_one_is_required() {
    for name in [
        "",
        "shop",
        "_",
        "_gateway",
        "9x",
        "A",
        "a-b",
        "a.b",
        "ab新",
        &"x".repeat(33),
    ] {
        let mut cfg = draft();
        cfg["routes"][0]["aggregate"]["sources"][1]["name"] = json!(name);
        assert!(!valid(&cfg), "{name}");
    }
    for (pointer, value) in [
        ("/routes/0/aggregate/sources/0/required", json!(false)),
        ("/routes/0/aggregate/sources/1/serviceId", json!("unknown")),
        ("/routes/0/aggregate/sources/1/serviceId", json!("shop")),
        ("/routes/0/aggregate/sources/1/path", json!("/more")),
        ("/services/1/aggregatePaths", json!([])),
        ("/services/1/aggregatePaths", json!(["/", "/"])),
        ("/services/1/allowIps", json!(["192.0.2.1/33"])),
        ("/services/1/denyIps", json!(["not-an-ip"])),
    ] {
        let mut cfg = draft();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        cfg.pointer_mut(parent).unwrap()[key] = value;
        assert!(!valid(&cfg), "{pointer}");
    }
    for count in 0..=5 {
        let mut cfg = draft();
        let sources = cfg["routes"][0]["aggregate"]["sources"]
            .as_array_mut()
            .unwrap();
        sources.push(json!({"name":"x".repeat(32),"serviceId":"shop","path":"/more"}));
        sources.push(json!({"name":"x_2","serviceId":"news","path":"/detail"}));
        sources.push(json!({"name":"extra","serviceId":"news","path":"/extra"}));
        sources.truncate(count);
        cfg["services"][1]["aggregatePaths"] = json!(["/", "/detail", "/extra"]);
        assert_eq!(valid(&cfg), (2..=4).contains(&count), "{count}");
    }
}

#[test]
fn service_opt_in_constrains_all_nodes_even_before_binding() {
    let mut base = draft();
    base["routes"] = json!([]);
    for (key, value) in [
        ("protocol", json!("tcp")),
        ("protocol", json!("udp")),
        ("protocol", json!("h2c")),
        ("protocol", json!("https")),
        ("llm", json!(true)),
        ("preserveHost", json!(true)),
        ("hostHeader", json!({"mode":"requestName"})),
        ("hostHeader", json!({"mode":"fixed","value":"origin.test"})),
        ("retries", json!(1)),
    ] {
        let mut cfg = base.clone();
        cfg["services"][0][key] = value;
        assert!(!valid(&cfg), "{key}");
        cfg["services"][0]["aggregatePaths"] = json!([]);
        assert!(valid(&cfg), "{key}");
    }
    for host in [
        "example.org",
        "[::1]",
        "::",
        "ff02::1",
        "0.0.0.0",
        "0.1.2.3",
        "224.0.0.1",
        "240.0.0.1",
        "255.255.255.255",
        "::ffff:0.0.0.0",
        "::ffff:224.1.2.3",
        "::ffff:255.255.255.255",
    ] {
        let mut cfg = base.clone();
        cfg["services"][0]["endpoints"]
            .as_array_mut()
            .unwrap()
            .push(json!({"host":host,"port":9010,"backup":true,"drain":true}));
        assert!(!valid(&cfg), "{host}");
    }
    for host in [
        "127.0.0.1",
        "::1",
        "::ffff:127.0.0.1",
        "10.0.0.2",
        "2001:db8::3",
    ] {
        let mut cfg = base.clone();
        cfg["services"][1]["endpoints"][0]["host"] = json!(host);
        assert!(valid(&cfg), "{host}");
    }
    for name in ["", "edge.123", "news.example.org", "192.0.2.5", "::1"] {
        let mut cfg = base.clone();
        cfg["services"][1]["serverName"] = json!(name);
        assert_eq!(
            valid(&cfg),
            super::ServerName::try_from(name).is_ok(),
            "{name}"
        );
    }
}

#[test]
fn all_tcp_listeners_and_the_online_admin_port_are_reserved() {
    for protocol in ["tcp", "tls", "http", "https", "udp"] {
        let mut cfg = draft();
        let mut extra = json!({"id":"extra","bind":"192.0.2.1","port":9001,"protocol":protocol});
        if protocol == "https" {
            cfg["certificates"] = json!([{"id":"site","keyFile":"site.key","certFile":"site.crt"}]);
            extra["certificateIds"] = json!(["site"]);
        }
        cfg["listeners"].as_array_mut().unwrap().push(extra);
        assert_eq!(valid(&cfg), protocol == "udp", "{protocol}");
    }
    let mut cfg: Config = from_value(draft()).unwrap();
    validate(&cfg).unwrap();
    check_admin_port(&cfg, 9002).unwrap();
    assert!(check_admin_port(&cfg, 9001).is_err());
    cfg.routes.clear();
    assert!(check_admin_port(&cfg, 9001).is_err());
    cfg.services[1].aggregate_paths.clear();
    check_admin_port(&cfg, 9001).unwrap();
}

#[test]
fn authentication_and_shared_policy_headers_are_checked_together() {
    for ids in [
        json!([]),
        json!(["cors"]),
        json!(["read", "read"]),
        json!(["read", "missing"]),
    ] {
        let mut cfg = draft();
        cfg["routes"][0]["policyIds"] = ids;
        assert!(!valid(&cfg));
    }
    let mut cfg = draft();
    cfg["policies"][0] = json!({"id":"read","plugin":{"id":"authorize","credential":"bearer"}});
    assert!(!valid(&cfg));
    cfg["policies"][0]["consumers"] = json!([{"id":"viewer","keyEnvs":["GATEPINE_KEY_DEMO"]}]);
    assert!(valid(&cfg));
    cfg["policies"][0]["apiKeyEnv"] = json!("GATEPINE_KEY_SHOP");
    assert!(!valid(&cfg));
    for (field, value) in [
        ("requestHeaders", json!({"X-Tag":"new"})),
        ("removeRequestHeaders", json!(["X-Tag"])),
        ("denyIps", json!(["invalid"])),
    ] {
        let mut cfg = draft();
        cfg["policies"][1][field] = value;
        assert!(!valid(&cfg), "{field}");
    }
    for key in [
        "Content-Type",
        "CACHE-CONTROL",
        "Content-length",
        "content-ENCODING",
        "Transfer-Encoding",
    ] {
        let mut cfg = draft();
        cfg["policies"][1]["responseHeaders"][key] = json!("x");
        assert!(!valid(&cfg), "set {key}");
        let mut cfg = draft();
        cfg["policies"][1]["removeResponseHeaders"] = json!([key]);
        assert!(!valid(&cfg), "remove {key}");
    }
}

#[test]
fn effective_plugin_deadline_must_fit_strictly_inside_the_parent_budget() {
    assert_eq!(PluginBinding::default().effective_timeout_ms(), 500);
    for parent in [0, 49, 50, 499, 500, 501, 5000, 5001] {
        let mut cfg = draft();
        cfg["routes"][0]["aggregate"]["timeoutMs"] = json!(parent);
        let in_range = (50..=5000).contains(&parent);
        assert_eq!(valid(&cfg), in_range, "parent {parent}");
        for plugin in [0, 49, 50, 499, 500, 501, 5000] {
            cfg["policies"][1]["plugin"] = json!({"id":"authorize","timeoutMs":plugin});
            let effective = if plugin == 0 { 500 } else { plugin };
            assert_eq!(
                valid(&cfg),
                in_range && effective < parent,
                "parent {parent}, plugin {plugin}"
            );
        }
    }
}
