//! Explain a proposed route using the same selection as the live data plane.
use super::{normalize_path, redirect_code, rewrite, select, validate};
use crate::model::Config;
use anyhow::{Context, Result, ensure};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Method, uri::Authority};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Input {
    config: Config,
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
}

pub fn simulate(input: Value) -> Result<Value> {
    let req: Input = serde_json::from_value(input).context("请检查试算请求字段")?;
    validate(&req.config)?;
    let listener = req
        .config
        .listeners
        .iter()
        .find(|l| l.id == req.listener_id)
        .context("未找到指定监听器")?;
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
    let mut headers = HeaderMap::new();
    let mut query = String::new();
    let mut path = "/".to_owned();
    let mut method = "";
    if web {
        method = if req.method.is_empty() {
            "GET"
        } else {
            &req.method
        };
        Method::from_bytes(method.as_bytes()).context("请求方法无效")?;
        let (raw, suffix) = req.path.split_once('?').unwrap_or((&req.path, ""));
        path = normalize_path(if raw.is_empty() { "/" } else { raw })?.into_owned();
        query.push_str(suffix);
        url::form_urlencoded::Serializer::new(&mut query)
            .extend_pairs(req.query)
            .finish();
        for (name, val) in req.headers {
            headers.try_append(
                HeaderName::from_bytes(name.as_bytes())?,
                HeaderValue::from_str(&val)?,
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
        &req.config,
        &req.listener_id,
        &host,
        &path,
        method,
        &headers,
        &query,
    ) else {
        reasons.push("没有符合当前监听器和请求条件的路由".into());
        return Ok(
            json!({"routeId":"","action":"noMatch","target":"","path":"","reasons":reasons}),
        );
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
            let count = req
                .config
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
        reasons.push(format!("返回 HTTP {} 重定向", redirect_code(route)));
    }
    if route.canary_percent > 0 {
        reasons.push(format!(
            "主服务 {} 占 {}%，灰度服务 {} 占 {}%。实际请求按比例分流，试算不抽样",
            route.service_id,
            100 - route.canary_percent,
            route.canary_service_id,
            route.canary_percent
        ));
    }
    let path = if web {
        rewrite(route, &path)
    } else {
        String::new()
    };
    let mut result = json!({"routeId":route.id,"action":route.action,"target":target,"path":path,"reasons":reasons});
    if route.action == "redirect" {
        result["redirectCode"] = redirect_code(route).into();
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
            assert!(!result.to_string().contains("hidden"));
            assert!(!result.to_string().contains("#state"));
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
        }
    }
}
