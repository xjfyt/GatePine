use super::{Config, compare, simulate};
use serde_json::{Value, json};

fn request() -> Value {
    json!({
        "config": {
            "listeners": [{"id":"web","protocol":"http","bind":"127.0.0.1","port":8000}],
            "services": [
                {"id":"catalog-api","protocol":"http","aggregatePaths":["/v1/catalog"],
                 "endpoints":[{"host":"127.0.0.1","port":18081}]},
                {"id":"notice-api","protocol":"http","aggregatePaths":["/current"],
                 "allowIps":["192.0.2.0/24"],"endpoints":[{"host":"127.0.0.1","port":18082}]}
            ],
            "policies": [{
                "id":"read","apiKeyEnv":"GATEPINE_KEY_OFFLINE","corsOrigins":["https://app.example.org"],
                "plugin":{"id":"offline-demo","timeoutMs":100,"report":true}
            }],
            "routes": [{
                "id":"shop","listenerId":"web","host":"shop.example.org","pathPrefix":"/home",
                "exactPath":true,"methods":["GET"],"action":"aggregate","policyIds":["read"],
                "aggregate":{"sources":[
                    {"name":"catalog","serviceId":"catalog-api","path":"/v1/catalog"},
                    {"name":"notice","serviceId":"notice-api","path":"/current","required":false}
                ]}
            }]
        },
        "listenerId":"web","host":"shop.example.org","path":"/home","peerIp":"192.0.2.10",
        "headers":{"Authorization":"Bearer private-sample","Content-Length":"0"}
    })
}

fn check_redaction(result: &Value) {
    let text = result.to_string();
    for marker in [
        "GATEPINE_KEY_",
        "offline-demo",
        "private-",
        "192.0.2.",
        "198.51.100.",
        "127.0.0.",
    ] {
        assert!(!text.contains(marker), "unexpected {marker}");
    }
}

#[test]
fn one_parent_authorization_and_ordered_sources_without_online_checks_running() {
    let mut req = request();
    let result = simulate(req.clone()).unwrap();
    assert_eq!(result["action"], "aggregate");
    assert_eq!(result["target"], "");
    assert_eq!(result["path"], "/home");
    assert_eq!(result["branches"].as_array().unwrap().len(), 1);
    let branch = &result["branches"][0];
    assert_eq!(branch["serviceId"], "");
    assert_eq!(branch["percent"], 100);
    assert_eq!(branch["outcome"], "pass");
    let checks = branch["onlineChecks"].to_string();
    assert_eq!(checks.matches("密钥").count(), 1);
    assert_eq!(checks.matches("插件").count(), 1);
    assert!(checks.contains("聚合"));
    assert_eq!(
        result["aggregate"],
        json!({"timeoutMs":1000,"sources":[
            {"name":"catalog","serviceId":"catalog-api","path":"/v1/catalog","required":true,"access":"allow"},
            {"name":"notice","serviceId":"notice-api","path":"/current","required":false,"access":"allow"}
        ]})
    );
    check_redaction(&result);
    req["headers"] = json!({});
    assert_eq!(simulate(req).unwrap(), result);
}

#[test]
fn open_sources_can_share_a_service_and_consumer_identity_stays_online() {
    let mut req = request();
    req["peerIp"] = json!("");
    let cfg = &mut req["config"];
    cfg["policies"][0] = json!({
        "id":"read","consumers":[{"id":"private-user","keyEnvs":["GATEPINE_KEY_OFFLINE"]}]
    });
    cfg["services"][0]["aggregatePaths"] = json!(["/v1/catalog", "/current"]);
    cfg["routes"][0]["aggregate"]["sources"][1]["serviceId"] = json!("catalog-api");
    let result = simulate(req).unwrap();
    assert_eq!(result["peerSource"], "unknown");
    assert_eq!(result["branches"][0]["outcome"], "pass");
    assert!(
        result["branches"][0]["onlineChecks"]
            .to_string()
            .contains("调用方")
    );
    assert_eq!(result["aggregate"]["sources"][1]["access"], "allow");
    check_redaction(&result);
}

#[test]
fn source_acls_are_independent_even_for_optional_sources_and_invalid_forwarding() {
    let mut req = request();
    req["peerIp"] = json!("");
    let result = simulate(req.clone()).unwrap();
    assert_eq!(result["branches"][0]["outcome"], "unknown");
    assert_eq!(result["aggregate"]["sources"][0]["access"], "allow");
    assert_eq!(result["aggregate"]["sources"][1]["access"], "unknown");

    req["config"]["listeners"][0]["trustedProxies"] = json!(["198.51.100.1"]);
    req["peerIp"] = json!("::ffff:198.51.100.1");
    let result = simulate(req.clone()).unwrap();
    assert_eq!(result["peerSource"], "invalid");
    assert_eq!(result["branches"][0]["status"], 400);
    assert_eq!(result["aggregate"]["sources"][1]["access"], "unknown");
    req["headers"]["X-Forwarded-For"] = json!("198.51.100.2");
    req["path"] = json!("/home?private-query");
    let result = simulate(req.clone()).unwrap();
    assert_eq!(result["peerSource"], "forwarded");
    assert_eq!(result["aggregate"]["sources"][1]["access"], "deny");
    assert_eq!(result["branches"][0]["status"], 403);
    assert_eq!(result["branches"][0]["onlineChecks"], json!([]));
    check_redaction(&result);

    req["headers"]["X-Forwarded-For"] = json!("::ffff:192.0.2.10");
    req["config"]["services"][0]["denyIps"] = json!(["192.0.2.10"]);
    let result = simulate(req).unwrap();
    assert_eq!(result["branches"][0]["status"], 403);
    assert_eq!(result["aggregate"]["sources"][0]["access"], "deny");
    assert_eq!(result["aggregate"]["sources"][1]["access"], "allow");
}

#[test]
fn get_restrictions_apply_before_policies_and_do_not_change_cors_preflights() {
    for extra in [
        json!({"path":"/home?"}),
        json!({"path":"/home?key=private-query"}),
        json!({"query":{"key":"private-map"}}),
        json!({"headers":{"Range":"bytes=1-2"}}),
        json!({"headers":{"iF-None-Match":"private-etag"}}),
        json!({"headers":{"If-Custom":"private-condition"}}),
        json!({"headers":{"Upgrade":"websocket"}}),
        json!({"headers":{"Content-Length":"5"}}),
        json!({"headers":{"Transfer-Encoding":"chunked"}}),
        json!({"headers":{"Trailer":"x-test"}}),
    ] {
        let mut req = request();
        req["config"]["policies"][0]["denyIps"] = json!(["192.0.2.10"]);
        req.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        let result = simulate(req).unwrap();
        assert_eq!(result["branches"][0]["status"], 400, "{extra}");
        assert_eq!(result["branches"][0]["onlineChecks"], json!([]));
        check_redaction(&result);
    }
    let mut req = request();
    req["method"] = json!("OPTIONS");
    req["query"] = json!({"key":"private-map"});
    req["headers"] = json!({
        "Origin":"https://app.example.org","Access-Control-Request-Method":"GET","Range":"bytes=1-2"
    });
    let result = simulate(req.clone()).unwrap();
    assert_eq!(result["branches"][0]["status"], 204);
    assert_eq!(result["branches"][0]["onlineChecks"], json!([]));
    req["config"]["policies"][0]["denyIps"] = json!(["192.0.2.10"]);
    let result = simulate(req.clone()).unwrap();
    assert_eq!(result["branches"][0]["status"], 403);
    assert_eq!(result["aggregate"]["sources"][1]["access"], "allow");
    req["method"] = json!("POST");
    let result = simulate(req).unwrap();
    assert_eq!(result["action"], "noMatch");
    assert!(result.get("aggregate").is_none());
}

fn batch() -> (Config, Value) {
    let mut sample = request();
    let config = sample.as_object_mut().unwrap().remove("config").unwrap();
    let active = serde_json::from_value(config.clone()).unwrap();
    let mut miss = sample.clone();
    miss["path"] = json!("/other");
    (
        active,
        json!({"config":config,"baseRevision":7,"samples":[sample, miss]}),
    )
}

#[test]
fn comparison_explains_service_and_permission_changes_even_with_identical_verdicts() {
    let (active, input) = batch();
    for (field, value, changed, hint) in [
        ("note", json!("private-note"), false, ""),
        (
            "aggregatePaths",
            json!(["/current", "/private-unused"]),
            true,
            "聚合路径许可",
        ),
        ("denyIps", json!(["192.0.2.11"]), true, "来源限制"),
        (
            "endpoints",
            json!([{"host":"127.0.0.2","port":18083}]),
            true,
            "notice-api",
        ),
        ("maxInFlight", json!(3), true, "notice-api"),
    ] {
        let mut req = input.clone();
        req["config"]["services"][1][field] = value;
        let result = compare(req, 7, &active).unwrap();
        let row = &result["results"][0];
        assert_eq!(row["before"], row["after"]);
        assert_eq!(row["changed"], changed, "{field}");
        if changed {
            assert!(row["changes"].to_string().contains(hint));
        } else {
            assert_eq!(row["changes"], json!([]));
        }
        assert_eq!(result["results"][1]["changed"], false);
        check_redaction(&result);
    }
}

#[test]
fn comparison_preserves_each_versions_source_acl_and_parent_policy() {
    let (active, mut req) = batch();
    req["samples"][1]["path"] = json!("/home?secret=private-query");
    req["samples"][1]["query"] = json!({"private-key":"private-value"});
    req["config"]["policies"][0]["apiKeyEnv"] = json!("GATEPINE_KEY_ROTATED");
    let result = compare(req.clone(), 7, &active).unwrap();
    let row = &result["results"][0];
    assert_eq!(row["before"], row["after"]);
    assert_eq!(row["changed"], true);
    assert!(row["changes"].to_string().contains("策略"));
    assert_eq!(result["results"][1]["after"]["branches"][0]["status"], 400);
    check_redaction(&result);

    req["config"]["services"][1]["denyIps"] = json!(["192.0.2.10"]);
    req["config"]["routes"][0]["aggregate"]["timeoutMs"] = json!(600);
    let result = compare(req.clone(), 7, &active).unwrap();
    let row = &result["results"][0];
    assert_eq!(row["before"]["aggregate"]["sources"][1]["access"], "allow");
    assert_eq!(row["after"]["aggregate"]["sources"][1]["access"], "deny");
    assert_eq!(row["before"]["branches"][0]["outcome"], "pass");
    assert_eq!(row["after"]["branches"][0]["status"], 403);
    assert_eq!(row["after"]["aggregate"]["timeoutMs"], 600);
    check_redaction(&result);

    req["config"]["services"][1]["aggregatePaths"] = json!([]);
    assert!(compare(req, 7, &active).is_err());
}
