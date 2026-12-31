//! Explain candidate routes with the same matchers as the live data plane.
//! Do not construct an Index here. Its policy table loads real credentials.
use super::{normalize_path, redirect_code, rewrite, select, validate};
use crate::model::{AffinitySource, Config, Listener};
use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    extract::Request,
    http::{HeaderName, HeaderValue, Method, uri::Authority},
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[cfg(test)]
mod affinity_tests;
#[cfg(test)]
mod aggregate_tests;
mod comparison;
mod decisions;
pub use comparison::compare;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Sample {
    listener_id: String,
    #[serde(default)]
    host: String,
    #[serde(default)]
    path: String,
    #[serde(default)]
    method: String,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    #[serde(default)]
    query: BTreeMap<String, String>,
    #[serde(default)]
    peer_ip: String,
}

fn validate_candidate(cfg: &Config) -> Result<()> {
    validate(cfg)?;
    crate::policy::validate(cfg)
}

fn sample(input: Value) -> Result<Sample> {
    // Input errors must not embed header or query values from deserialization.
    ensure!(input.is_object(), "试算样例必须为对象");
    serde_json::from_value(input).map_err(|_| anyhow::anyhow!("请检查试算请求字段"))
}

pub fn simulate(mut input: Value) -> Result<Value> {
    let candidate = input
        .as_object_mut()
        .and_then(|fields| fields.remove("config"))
        .context("缺少试算配置")?;
    let cfg: Config =
        serde_json::from_value(candidate).map_err(|_| anyhow::anyhow!("请检查试算配置字段"))?;
    validate_candidate(&cfg)?;
    let req = sample(input)?;
    let listener = cfg
        .listeners
        .iter()
        .find(|l| l.id == req.listener_id)
        .context("未找到指定监听器")?;
    explain(&cfg, listener, &req)
}

fn unmatched(reasons: Vec<String>, web: bool) -> Value {
    let mut branch = json!({
        "serviceId": "", "percent": 100, "outcome": "noMatch",
        "reasons": [], "onlineChecks": []
    });
    if web {
        branch["status"] = 404.into();
    }
    json!({
        "routeId": "", "action": "noMatch", "target": "", "path": "", "reasons": reasons,
        "peerSource": "unknown", "policyIds": [], "branches": [branch]
    })
}

fn explain(cfg: &Config, listener: &Listener, req: &Sample) -> Result<Value> {
    let peer = (!req.peer_ip.is_empty())
        .then(|| req.peer_ip.parse().context("直接连接 IP 的格式无效"))
        .transpose()?;
    let web = matches!(listener.protocol.as_str(), "http" | "https");
    let mut host = String::new();
    if web || (listener.protocol == "tls" && !req.host.is_empty()) {
        let authority = req.host.parse::<Authority>().context("域名格式无效")?;
        ensure!(
            !req.host.contains('@') && !authority.host().is_empty(),
            "域名格式无效"
        );
        host = authority.host().trim_end_matches('.').to_owned();
    }
    let mut request = Request::new(Body::empty());
    let mut query = String::new();
    let mut path = "/".to_owned();
    if web {
        *request.method_mut() = if req.method.is_empty() {
            Method::GET
        } else {
            Method::from_bytes(req.method.as_bytes()).context("请求方法无效")?
        };
        let (raw, suffix) = req.path.split_once('?').unwrap_or((&req.path, ""));
        path = normalize_path(if raw.is_empty() { "/" } else { raw })?.into_owned();
        query.push_str(suffix);
        url::form_urlencoded::Serializer::new(&mut query)
            .extend_pairs(&req.query)
            .finish();
        for (name, val) in &req.headers {
            request.headers_mut().try_append(
                HeaderName::from_bytes(name.as_bytes())?,
                HeaderValue::from_str(val)?,
            )?;
        }
    }
    let mut reasons = vec![format!(
        "监听器 {} · {} {}",
        listener.id,
        listener.protocol.to_uppercase(),
        listener.port
    )];
    let Some(route) = select(
        cfg,
        &req.listener_id,
        &host,
        &path,
        if web { request.method().as_str() } else { "" },
        request.headers(),
        &query,
    ) else {
        reasons.push("没有符合当前监听器和请求条件的路由".into());
        return Ok(unmatched(reasons, web));
    };
    if web {
        let mode = if route.exact_path {
            "精确路径"
        } else {
            "路径前缀"
        };
        reasons.push(format!(
            "域名规则 {}，{mode} {}，优先级 {}",
            route.host, route.path_prefix, route.priority
        ));
        reasons.push(format!(
            "满足方法限制、{} 个请求头和 {} 个查询条件",
            route.headers.len(),
            route.query.len()
        ));
    } else if listener.protocol == "tls" {
        reasons.push(format!("SNI 匹配 {}", route.host));
    }
    let target = match route.action.as_str() {
        "ai" => {
            let count = cfg
                .ai_targets
                .iter()
                .filter(|t| t.route_id == route.id)
                .count();
            reasons.push(format!(
                "移除入口前缀，按请求中的模型别名在 {count} 个 AI 部署中选择上游"
            ));
            &route.id
        }
        "static" => route.mount.as_str(),
        "redirect" => route.redirect.split(['?', '#']).next().unwrap_or_default(),
        _ => route.service_id.as_str(),
    };
    if web && route.strip_prefix {
        reasons.push("移除匹配的路径前缀".into());
    } else if !route.rewrite_prefix.is_empty() {
        reasons.push(format!(
            "将匹配的路径前缀替换为 {}，保留查询参数",
            route.rewrite_prefix
        ));
    }
    if route.action == "redirect" {
        reasons.push(format!("重定向动作配置为 HTTP {}", redirect_code(route)));
        if route.redirect_keep_query {
            reasons.push("同站重定向保留非空原查询串".into());
        }
    }
    // The synthetic request carries headers only. Even a trailing '?' is a query.
    let raw_query = (!query.is_empty() || req.path.contains('?')).then_some(query.as_str());
    let decision = decisions::evaluate(cfg, listener, route, peer, &request, raw_query)?;
    if let Some(plan) = &route.aggregate {
        reasons.push(format!(
            "聚合 {} 个源，所有源都须允许此来源，包括可选源",
            plan.sources.len()
        ));
    }
    if route.canary_percent > 0 {
        let split = if route.affinity.is_none() {
            "实际请求按比例分流，试算不抽样"
        } else if route.canary_percent == 100 {
            "全部切换到灰度服务，仍需通过两层来源检查"
        } else {
            "按来源 IP 稳定分组，实际请求占比可能不同"
        };
        reasons.push(format!(
            "主服务 {} 占 {}%，灰度服务 {} 占 {}%。{split}",
            route.service_id,
            100 - route.canary_percent,
            route.canary_service_id,
            route.canary_percent
        ));
    }
    if let Some(affinity) = route.affinity {
        match affinity.source {
            AffinitySource::ClientIp if decision.source == "unknown" => {
                reasons.push("请填写直接连接 IP 以确认来源".into())
            }
            AffinitySource::Consumer => {
                reasons.push("按认证后的调用方保持节点，身份和实际节点需在线确认".into())
            }
            _ => {}
        }
    }
    let path = if web {
        rewrite(route, &path)
    } else {
        String::new()
    };
    let mut result = json!({
        "routeId":route.id, "action":route.action, "target":target, "path":path, "reasons":reasons,
        "peerSource":decision.source, "policyIds":route.policy_ids, "branches":decision.branches
    });
    if let Some(plan) = &route.aggregate {
        result["aggregate"] = json!({"timeoutMs":plan.timeout_ms,"sources":decision.sources});
    }
    if let Some(affinity) = route.affinity {
        result["affinity"] = json!({"source":affinity.source,"sticky":affinity.sticky});
        if let Some(id) = decision.candidate_service_id {
            result["affinity"]["candidateServiceId"] = id.into();
        }
    }
    if route.action == "redirect" {
        result["redirectCode"] = redirect_code(route).into();
        if route.redirect_keep_query {
            result["redirectKeepQuery"] = true.into();
        }
    }
    if route.canary_percent > 0 {
        result["canaryServiceId"] = route.canary_service_id.as_str().into();
        result["canaryPercent"] = route.canary_percent.into();
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn example() -> Value {
        json!({
            "config":{
                "listeners":[{"id":"web","protocol":"http","bind":"127.0.0.1","port":8000}],
                "services":[{"id":"api","protocol":"http","endpoints":[{"host":"example.org","port":80}]}],
                "routes":[{"id":"api","listenerId":"web","host":"demo.example.org",
                    "pathPrefix":"/api","action":"proxy","serviceId":"api","stripPrefix":true,
                    "methods":["GET"],"headers":{"x-region":"west"},"query":{"key":"hidden","q":"a+b"}}]
            },
            "listenerId":"web","host":"DEMO.example.org:8000","path":"/api/orders?key=hidden",
            "headers":{"X-Region":"west"},"query":{"q":"a+b"}
        })
    }

    #[test]
    fn matches_conditions_and_redacts_query_and_headers() {
        let result = simulate(example()).unwrap();
        assert_eq!(result["target"], "api");
        assert_eq!(result["path"], "/orders");
        assert!(!result.to_string().contains("hidden"));
        assert!(!result.to_string().contains("west"));
        assert!(result.get("redirectCode").is_none());
        assert!(result.get("canaryPercent").is_none());
        assert!(result.get("canaryServiceId").is_none());
    }

    #[test]
    fn exact_path_simulation_normalizes_and_reports_both_services_without_sampling() {
        let mut req = example();
        req["config"]["services"].as_array_mut().unwrap().push(json!({
            "id":"trial","protocol":"https","endpoints":[{"host":"trial.example.org","port":443}]
        }));
        let route = &mut req["config"]["routes"][0];
        route["exactPath"] = json!(true);
        route["canaryServiceId"] = json!("trial");
        route["canaryPercent"] = json!(100);
        assert_eq!(simulate(req.clone()).unwrap()["action"], "noMatch");
        req["path"] = json!("/%61pi?key=hidden");
        let result = simulate(req.clone()).unwrap();
        assert_eq!(result, simulate(req).unwrap());
        assert_eq!(result["target"], "api");
        assert_eq!(result["canaryServiceId"], "trial");
        assert_eq!(result["canaryPercent"], 100);
        assert_eq!(result["path"], "/");
        assert!(!result.to_string().contains("hidden"));
    }

    #[test]
    fn replacement_simulates_forwarded_path_and_keeps_query_private() {
        let mut req = example();
        let route = &mut req["config"]["routes"][0];
        route["stripPrefix"] = json!(false);
        route["rewritePrefix"] = json!("/private/v2");
        let result = simulate(req).unwrap();
        assert_eq!(result["path"], "/private/v2/orders");
        assert!(!result.to_string().contains("hidden"));
        assert!(result.get("redirectCode").is_none());
    }

    #[test]
    fn redirect_includes_effective_code_without_target_credentials() {
        for (code, effective) in [
            (0, 307),
            (301, 301),
            (302, 302),
            (303, 303),
            (307, 307),
            (308, 308),
        ] {
            let mut req = example();
            req["config"]["routes"][0] = json!({
                "id":"redirect","listenerId":"web","host":"demo.example.org",
                "pathPrefix":"/api","action":"redirect","redirectCode":code,
                "redirect":"https://www.example.org/app?private=hidden#state"
            });
            let result = simulate(req).unwrap();
            assert_eq!(result["target"], "https://www.example.org/app");
            assert_eq!(result["redirectCode"], effective);
            assert!(result.get("redirectKeepQuery").is_none());
            assert!(!result.to_string().contains("hidden"));
            assert!(!result.to_string().contains("#state"));
        }
    }

    #[test]
    fn redirect_query_comparison_distinguishes_policy_and_result_without_revealing_input() {
        let mut input = example();
        let mut config = input.as_object_mut().unwrap().remove("config").unwrap();
        config["routes"][0] = json!({
            "id":"local","listenerId":"web","host":"demo.example.org","pathPrefix":"/api",
            "action":"redirect","redirect":"/new/","redirectCode":301
        });
        let active = serde_json::from_value(config.clone()).unwrap();
        config["routes"][0]["redirectKeepQuery"] = json!(true);
        let mut samples = Vec::new();
        for path in ["/api", "/api?", "/api?x=hidden&x=2", "/api?x=hidden%g0"] {
            input["path"] = json!(path);
            input["query"] = json!({});
            samples.push(input.clone());
        }
        input["path"] = json!("/api?x=hidden");
        input["query"] = json!({"extra":"+".repeat(6000)});
        samples.push(input);
        let result = compare(
            json!({"baseRevision":2,"config":config,"samples":samples}),
            2,
            &active,
        )
        .unwrap();
        assert!(!result.to_string().contains("hidden"));
        let rows = result["results"].as_array().unwrap();
        assert_eq!(rows.len(), 5);
        for (row, status) in rows.iter().zip([301, 301, 301, 400, 414]) {
            assert_eq!(row["changed"], true);
            assert!(row["before"].get("redirectKeepQuery").is_none());
            assert_eq!(row["before"]["branches"][0]["status"], 301);
            let after = &row["after"];
            assert_eq!(after["redirectKeepQuery"], true);
            assert_eq!(after["target"], "/new/");
            assert_eq!(after["path"], "/api");
            assert_eq!(after["branches"][0]["status"], status);
            assert_eq!(
                after["branches"][0]["outcome"],
                if status == 301 { "redirect" } else { "deny" }
            );
        }
    }

    #[test]
    fn duplicate_query_does_not_match() {
        let mut req = example();
        req["query"]["key"] = json!("hidden");
        let result = simulate(req).unwrap();
        assert_eq!(result["action"], "noMatch");
        assert_eq!(result["routeId"], "");
        assert!(result.get("redirectCode").is_none());
    }

    #[test]
    fn invalid_requests_fail_cleanly() {
        for (field, value) in [
            ("path", "/api/../"),
            ("listenerId", "absent"),
            ("host", "name@demo.example.org"),
        ] {
            let mut req = example();
            req[field] = json!(value);
            assert!(simulate(req).is_err());
        }
    }

    #[test]
    fn stream_routing_does_not_consume_http_fields() {
        for protocol in ["tls", "tcp", "udp"] {
            let upstream = if protocol == "tls" { "tcp" } else { protocol };
            let host = if protocol == "tls" {
                "demo.example.org"
            } else {
                ""
            };
            let req = json!({
                "config":{
                    "listeners":[{"id":"in","protocol":protocol,"bind":"127.0.0.1","port":9000}],
                    "services":[{"id":"queue","protocol":upstream,"endpoints":[{"host":"example.org","port":9001}]}],
                    "routes":[{"id":"forward","listenerId":"in","host":host,"action":"proxy","serviceId":"queue"}]
                },
                "listenerId":"in","host":host
            });
            let result = simulate(req).unwrap();
            assert_eq!(result["target"], "queue");
            assert_eq!(result["path"], "");
            assert_eq!(result["branches"][0]["outcome"], "pass");
        }
    }

    #[test]
    fn four_layer_acls_ignore_forwarded_headers_and_have_no_http_status() {
        let request = json!({
            "config":{
                "listeners":[{"id":"dns","protocol":"udp","bind":"127.0.0.1","port":15353}],
                "services":[{"id":"resolver","protocol":"udp","allowIps":["192.0.2.0/24"],
                    "endpoints":[{"host":"example.org","port":53}]}],
                "routes":[{"id":"in","listenerId":"dns","action":"proxy","serviceId":"resolver"}]
            },
            "listenerId":"dns","peerIp":"203.0.113.1","headers":{"X-Forwarded-For":"192.0.2.1"}
        });
        let result = simulate(request).unwrap();
        assert_eq!(result["peerSource"], "direct");
        assert_eq!(result["branches"][0]["outcome"], "deny");
        assert!(result["branches"][0].get("status").is_none());
    }

    #[test]
    fn comparison_highlights_redacted_targets_without_disclosing_their_queries() {
        let mut input = example();
        let mut config = input.as_object_mut().unwrap().remove("config").unwrap();
        config["routes"][0] = json!({
            "id":"legacy","listenerId":"web","host":"demo.example.org","pathPrefix":"/api",
            "action":"redirect","redirect":"/new?ref=old-hidden"
        });
        let active = serde_json::from_value(config.clone()).unwrap();
        config["routes"][0]["redirect"] = json!("/new?ref=other-hidden");
        let result = compare(
            json!({
                "baseRevision":2, "config": config, "samples":[input]
            }),
            2,
            &active,
        )
        .unwrap();
        let row = &result["results"][0];
        assert_eq!(row["before"], row["after"]);
        assert_eq!(row["changed"], true);
        assert_eq!(row["after"]["branches"][0]["outcome"], "redirect");
        assert!(!row.to_string().contains("hidden"));
    }

    #[test]
    fn source_and_policy_verdicts_do_not_use_business_credentials() {
        let mut req = example();
        req["config"]["policies"] = json!([{"id":"users","allowIps":["198.51.100.0/24"],
            "apiKeyEnv":"GATEPINE_KEY_EXAMPLE","corsOrigins":["https://app.example.org"],
            "plugin":{"id":"example","report":true}}]);
        req["config"]["routes"][0]["policyIds"] = json!(["users"]);
        req["headers"]["Origin"] = json!("https://other.example.org");
        assert_eq!(
            simulate(req.clone()).unwrap()["branches"][0]["outcome"],
            "unknown"
        );
        req["peerIp"] = json!("::ffff:198.51.100.12");
        let result = simulate(req.clone()).unwrap();
        let branch = &result["branches"][0];
        assert_eq!(branch["outcome"], "pass");
        assert!(branch["reasons"].to_string().contains("不授予"));
        assert!(branch["onlineChecks"].to_string().contains("密钥"));
        assert!(branch["onlineChecks"].to_string().contains("插件"));
        assert!(!result.to_string().contains("GATEPINE_KEY_EXAMPLE"));
        req["config"]["policies"][0]["denyIps"] = json!(["198.51.100.12"]);
        let result = simulate(req).unwrap();
        assert_eq!(result["branches"][0]["status"], 403);
        assert_eq!(result["branches"][0]["onlineChecks"], json!([]));
    }
}
