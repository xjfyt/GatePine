use super::{compare, simulate};
use serde_json::{Value, json};

fn sample() -> Value {
    json!({
        "config": {
            "listeners": [{"id":"web", "protocol":"http", "bind":"127.0.0.1", "port":8000}],
            "services": [
                {"id":"stable", "protocol":"http", "endpoints":[{"host":"a.example.org","port":8080}]},
                {"id":"trial", "protocol":"http", "endpoints":[{"host":"b.example.org","port":8080}]}
            ],
            "routes": [{
                "id":"orders", "listenerId":"web", "host":"orders.example.org", "pathPrefix":"/",
                "action":"proxy", "serviceId":"stable", "canaryServiceId":"trial", "canaryPercent":10,
                "affinity":{"source":"clientIp"}
            }]
        },
        "listenerId":"web", "host":"orders.example.org", "peerIp":"192.0.2.5"
    })
}

#[test]
fn predicts_only_the_candidate_and_preserves_both_acl_verdicts() {
    let mut request = sample();
    for (peer, percent, expected) in [
        ("192.0.2.5", 1, "trial"),
        ("::ffff:192.0.2.5", 1, "trial"),
        ("192.0.2.9", 11, "stable"),
        ("192.0.2.9", 12, "trial"),
        ("2001:db8::7", 50, "stable"),
        ("2001:db8::7", 51, "trial"),
        ("192.0.2.1", 100, "trial"),
    ] {
        request["peerIp"] = json!(peer);
        request["config"]["routes"][0]["canaryPercent"] = json!(percent);
        let result = simulate(request.clone()).unwrap();
        assert_eq!(result["target"], "stable");
        assert_eq!(
            result["affinity"],
            json!({
                "source":"clientIp", "sticky":false, "candidateServiceId":expected
            })
        );
        let branches = result["branches"].as_array().unwrap();
        assert_eq!(branches.len(), 2);
        for (branch, (service, share)) in branches
            .iter()
            .zip([("stable", 100 - percent), ("trial", percent)])
        {
            assert_eq!(branch["serviceId"], service);
            assert_eq!(branch["percent"], share);
            assert_eq!(branch["outcome"], "pass");
        }
        assert!(!result.to_string().contains(peer));
    }
}

#[test]
fn only_a_resolved_sample_source_can_choose_a_candidate() {
    let mut request = sample();
    request["config"]["listeners"][0]["trustedProxies"] = json!(["198.51.100.0/24"]);
    request["headers"] = json!({"X-Forwarded-For":"192.0.2.5, 192.0.2.9, 198.51.100.11"});
    for (peer, source, expected) in [
        ("192.0.2.5", "direct", "trial"),
        ("198.51.100.10", "forwarded", "stable"),
        ("::ffff:198.51.100.10", "forwarded", "stable"),
    ] {
        request["peerIp"] = json!(peer);
        let result = simulate(request.clone()).unwrap();
        assert_eq!(result["peerSource"], source);
        assert_eq!(result["affinity"]["candidateServiceId"], expected);
        assert!(!result.to_string().contains("192.0.2."));
        assert!(!result.to_string().contains("198.51.100."));
    }
    request["headers"] = json!({});
    let result = simulate(request.clone()).unwrap();
    assert_eq!(result["peerSource"], "invalid");
    assert_eq!(result["branches"][0]["status"], 400);
    assert!(result["affinity"].get("candidateServiceId").is_none());
    request["peerIp"] = json!("");
    for trusted in [json!(["198.51.100.0/24"]), json!([])] {
        request["config"]["listeners"][0]["trustedProxies"] = trusted;
        let result = simulate(request.clone()).unwrap();
        assert_eq!(result["peerSource"], "unknown");
        assert!(result["affinity"].get("candidateServiceId").is_none());
    }
}

#[test]
fn blocked_candidates_are_not_rerouted_and_primary_denial_precedes_selection() {
    let mut request = sample();
    request["config"]["routes"][0]["affinity"]["sticky"] = json!(true);
    request["config"]["services"][1]["denyIps"] = json!(["192.0.2.5"]);
    let result = simulate(request.clone()).unwrap();
    assert_eq!(result["affinity"]["candidateServiceId"], "trial");
    assert_eq!(result["branches"][0]["outcome"], "pass");
    assert_eq!(result["branches"][1]["status"], 403);
    assert_eq!(result["branches"][1]["onlineChecks"], json!([]));
    request["config"]["services"][0]["denyIps"] = json!(["192.0.2.5"]);
    request["config"]["routes"][0]["canaryPercent"] = json!(100);
    let result = simulate(request).unwrap();
    assert_eq!(
        result["affinity"],
        json!({"source":"clientIp", "sticky":true})
    );
    assert_eq!(result["branches"][0]["status"], 403);
    assert_eq!(result["branches"][1]["status"], 403);
}

#[test]
fn a_policy_denial_or_local_preflight_stops_before_sticky_node_selection() {
    let mut request = sample();
    request["config"]["routes"][0]["affinity"]["sticky"] = json!(true);
    request["config"]["routes"][0]["policyIds"] = json!(["users"]);
    request["config"]["policies"] = json!([{
        "id":"users", "denyIps":["192.0.2.5"], "corsOrigins":["https://client.example.org"],
        "consumers":[{"id":"orchid","keyEnvs":["GATEPINE_KEY_OFFLINE"]}]
    }]);
    request["method"] = json!("OPTIONS");
    request["headers"] = json!({
        "Origin":"https://client.example.org", "Access-Control-Request-Method":"GET"
    });
    for (deny, status) in [(true, 403), (false, 204)] {
        if !deny {
            request["config"]["policies"][0]["denyIps"] = json!([]);
        }
        let result = simulate(request.clone()).unwrap();
        assert_eq!(result["affinity"]["candidateServiceId"], "trial");
        assert_eq!(result["branches"][1]["status"], status);
        assert_eq!(result["branches"][1]["onlineChecks"], json!([]));
    }
}

#[test]
fn identity_and_node_selection_are_online_only() {
    let mut request = sample();
    request["config"]["policies"] = json!([{
        "id":"users", "consumers":[{"id":"orchid","keyEnvs":["GATEPINE_KEY_OFFLINE"],"rpm":1}]
    }]);
    let route = &mut request["config"]["routes"][0];
    route["policyIds"] = json!(["users"]);
    route["canaryPercent"] = json!(100);
    route["affinity"] = json!({"source":"consumer","sticky":true});
    let result = simulate(request.clone()).unwrap();
    request["headers"] = json!({"Authorization":"Bearer demonstration"});
    assert_eq!(result, simulate(request.clone()).unwrap());
    assert_eq!(
        result["affinity"],
        json!({"source":"consumer","sticky":true})
    );
    let checks = result["branches"][1]["onlineChecks"].to_string();
    assert!(checks.contains("调用方凭据") && checks.contains("节点保持"));
    for private in [
        "orchid",
        "GATEPINE_KEY_OFFLINE",
        "a.example.org",
        "b.example.org",
    ] {
        assert!(!result.to_string().contains(private));
    }
    let route = &mut request["config"]["routes"][0];
    route["canaryPercent"] = json!(0);
    route["canaryServiceId"] = json!("");
    route["affinity"]["source"] = json!("clientIp");
    let result = simulate(request).unwrap();
    assert_eq!(
        result["affinity"],
        json!({"source":"clientIp","sticky":true})
    );
}

#[test]
fn comparison_uses_each_versions_own_rules_without_affecting_legacy_output() {
    let mut input = sample();
    let mut config = input.as_object_mut().unwrap().remove("config").unwrap();
    config["routes"][0]
        .as_object_mut()
        .unwrap()
        .remove("affinity");
    let active = serde_json::from_value(config.clone()).unwrap();
    config["routes"][0]["affinity"] = json!({"source":"clientIp"});
    let mut miss = input.clone();
    miss["host"] = json!("other.example.org");
    let batch = json!({"baseRevision":5, "config":config, "samples":[input, miss]});
    let result = compare(batch, 5, &active).unwrap();
    let row = &result["results"][0];
    assert_eq!(row["changed"], true);
    assert!(row["before"].get("affinity").is_none());
    assert_eq!(row["after"]["affinity"]["candidateServiceId"], "trial");
    assert_eq!(row["before"]["branches"], row["after"]["branches"]);
    let row = &result["results"][1];
    assert_eq!(row["changed"], false);
    assert!(row["after"].get("affinity").is_none());
}
