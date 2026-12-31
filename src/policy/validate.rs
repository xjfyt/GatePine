use super::*;
use anyhow::{Result, ensure};
use std::collections::HashSet;

fn protected(key: &str) -> bool {
    matches!(
        key,
        "host"
            | "content-length"
            | "connection"
            | "upgrade"
            | "transfer-encoding"
            | "trailer"
            | "keep-alive"
            | "te"
            | "expect"
            | "proxy-connection"
            | "proxy-authorization"
            | "proxy-authenticate"
            | "authorization"
            | "cookie"
            | "set-cookie"
            | KEY_HEADER
            | "forwarded"
            | "x-real-ip"
            | "vary"
    ) || key.starts_with("x-forwarded-")
        || key.starts_with("access-control-")
}

fn headers_ok(fields: &BTreeMap<String, String>, remove: &[String]) -> bool {
    let mut names = HashSet::new();
    fields.len() <= 32
        && fields.iter().all(|(key, val)| {
            key.len() <= 128
                && val.len() <= 4096
                && HeaderName::from_bytes(key.as_bytes())
                    .is_ok_and(|name| !protected(name.as_str()) && names.insert(name))
                && HeaderValue::from_str(val).is_ok()
        })
        && remove.len() <= 32
        && remove.iter().all(|raw| {
            raw.len() <= 128
                && HeaderName::from_bytes(raw.as_bytes()).is_ok_and(|name| {
                    !protected(name.as_str())
                        && !matches!(
                            name.as_str(),
                            "content-encoding"
                                | "content-range"
                                | "content-type"
                                | "grpc-status"
                                | "grpc-message"
                                | "grpc-status-details-bin"
                                | "location"
                                | "cache-control"
                                | "www-authenticate"
                                | "retry-after"
                        )
                        && names.insert(name)
                })
        })
}

fn check(policy: &Policy) -> Result<()> {
    let id = &policy.id;
    ensure!(
        policy.note.chars().count() <= 512
            && !policy.note.contains(char::is_control)
            && !policy.note.contains(['\u{2028}', '\u{2029}']),
        "策略 {id} 备注须为单行且不超过 512 个字符"
    );
    ensure!(
        policy.rate_per_second <= 1_000_000,
        "策略 {id} 每秒上限过大"
    );
    ensure!(
        policy.max_body_bytes as u64 <= 16 * 1024 * 1024 * 1024,
        "策略 {id} 请求体上限超过 16 GiB"
    );
    for rules in [&policy.allow_ips, &policy.deny_ips] {
        ensure!(
            rules.len() <= 256 && rules.iter().all(|entry| crate::acl::parse(entry).is_some()),
            "策略 {id} 的 IP 黑白名单各允许最多 256 项 IP 或 CIDR"
        );
    }
    let env = &policy.api_key_env;
    ensure!(
        env.is_empty()
            || (env.len() <= 128
                && env
                    .strip_prefix("GATEPINE_KEY_")
                    .is_some_and(|suffix| !suffix.is_empty()
                        && suffix
                            .bytes()
                            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_'))),
        "策略 {id} 的密钥环境变量须以 GATEPINE_KEY_ 开头，只允许大写字母、数字和下划线"
    );
    ensure!(
        headers_ok(&policy.request_headers, &policy.remove_request_headers)
            && headers_ok(&policy.response_headers, &policy.remove_response_headers),
        "策略 {id} 请求头或响应头格式无效、重复、受保护或超出限额"
    );
    Ok(())
}

/// Normalize once at publication so equivalent lists in a different order can coexist.
#[derive(PartialEq, Eq)]
struct CorsRule<'a> {
    origins: Vec<&'a str>,
    headers: Vec<String>,
    credentials: bool,
    max_age: u32,
}

fn check_cors(p: &Policy) -> Result<Option<CorsRule<'_>>> {
    let id = &p.id;
    ensure!(
        p.cors_origin.is_empty() || p.cors_origins.is_empty(),
        "策略 {id} 不能同时设置单个来源和来源列表"
    );
    if !cors::enabled(p) {
        ensure!(
            !p.cors_credentials && p.cors_max_age == 0 && p.cors_headers.is_empty(),
            "策略 {id} 使用跨域选项时必须配置来源"
        );
        return Ok(None);
    }
    ensure!(
        p.cors_max_age <= 86400,
        "策略 {id} 预检缓存不能超过 86400 秒"
    );
    ensure!(
        p.cors_origins.len() <= 64 && p.cors_headers.len() <= 64,
        "策略 {id} 跨域来源及预检头各最多 64 项"
    );
    let mut origins = Vec::new();
    for item in cors::origins(p) {
        if item == "*" {
            ensure!(
                !p.cors_credentials && cors::origins(p).len() == 1,
                "策略 {id} 跨域通配来源不能与凭据或其他来源组合"
            );
        } else {
            ensure!(
                item.len() <= 512
                    && url::Url::parse(item).is_ok_and(|url| matches!(
                        url.scheme(),
                        "http" | "https"
                    ) && url
                        .origin()
                        .ascii_serialization()
                        == *item),
                "策略 {id} 的跨域来源须是 * 或规范的 HTTP(S) 来源，不含路径"
            );
        }
        origins.push(item.as_str());
    }
    let mut headers = Vec::new();
    for item in &p.cors_headers {
        ensure!(
            item.len() <= 128 && item != "*" && HeaderName::from_bytes(item.as_bytes()).is_ok(),
            "策略 {id} 的预检请求头必须是合法名称，不能使用 *"
        );
        headers.push(item.to_ascii_lowercase());
    }
    origins.sort_unstable();
    headers.sort_unstable();
    ensure!(
        !origins.windows(2).any(|w| w[0] == w[1]) && !headers.windows(2).any(|w| w[0] == w[1]),
        "策略 {id} 含有重复的跨域来源或预检头名称"
    );
    Ok(Some(CorsRule {
        origins,
        headers,
        credentials: p.cors_credentials,
        max_age: p.cors_max_age,
    }))
}

pub fn validate(config: &Config) -> Result<()> {
    ensure!(
        config.policies.len() <= MAX_POLICIES,
        "最多允许 {MAX_POLICIES} 个策略"
    );
    let mut index = HashMap::new();
    for p in &config.policies {
        ensure!(
            index.insert(p.id.as_str(), (p, check_cors(p)?)).is_none(),
            "重复策略 {}",
            p.id
        );
        check(p)?;
    }
    for route in &config.routes {
        let ids = &route.policy_ids;
        ensure!(
            ids.len() <= MAX_PER_ROUTE,
            "路由 {} 最多绑定 {MAX_PER_ROUTE} 个策略",
            route.id
        );
        let mut key = "";
        let mut cors_rule = None;
        for (i, id) in ids.iter().enumerate() {
            ensure!(
                !ids[..i].contains(id),
                "路由 {} 重复绑定策略 {id}",
                route.id
            );
            let (p, cors) = index
                .get(id.as_str())
                .ok_or_else(|| anyhow::anyhow!("路由 {} 缺失策略 {id}", route.id))?;
            if !p.api_key_env.is_empty() {
                ensure!(
                    key.is_empty() || key == p.api_key_env,
                    "路由 {} 指定了多个不同密钥",
                    route.id
                );
                key = &p.api_key_env;
            }
            if let Some(rule) = cors {
                ensure!(
                    cors_rule.is_none() || cors_rule == Some(rule),
                    "路由 {} 的跨域策略配置不一致",
                    route.id
                );
                cors_rule = Some(rule);
            }
        }
    }
    Ok(())
}
