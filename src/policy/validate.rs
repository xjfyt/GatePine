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

fn headers_ok(fields: &BTreeMap<String, String>) -> bool {
    let mut names = HashSet::new();
    fields.len() <= 32
        && fields.iter().all(|(key, val)| {
            key.len() <= 128
                && val.len() <= 4096
                && HeaderName::from_bytes(key.as_bytes())
                    .is_ok_and(|name| !protected(name.as_str()) && names.insert(name))
                && HeaderValue::from_str(val).is_ok()
        })
}

fn check(policy: &Policy) -> Result<()> {
    let id = &policy.id;
    ensure!(
        policy.rate_per_second <= 1_000_000,
        "策略 {id} 每秒上限过大"
    );
    ensure!(
        policy.max_body_bytes as u64 <= 16 * 1024 * 1024 * 1024,
        "策略 {id} 请求体上限超过 16 GiB"
    );
    ensure!(
        policy.allow_ips.len() <= 256
            && policy
                .allow_ips
                .iter()
                .all(|entry| entry.parse::<IpAddr>().is_ok() || entry.parse::<IpNet>().is_ok()),
        "策略 {id} 只允许最多 256 项 IP 或 CIDR"
    );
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
    let origin = &policy.cors_origin;
    ensure!(
        origin.is_empty()
            || origin == "*"
            || (origin.len() <= 512
                && url::Url::parse(origin).is_ok_and(|url| matches!(
                    url.scheme(),
                    "http" | "https"
                ) && url
                    .origin()
                    .ascii_serialization()
                    == *origin)),
        "策略 {id} 的 CORS 来源须是 * 或规范的 HTTP(S) 来源，不含路径"
    );
    ensure!(
        headers_ok(&policy.request_headers) && headers_ok(&policy.response_headers),
        "策略 {id} 请求头或响应头格式无效、重复、受保护或超出限额"
    );
    Ok(())
}

pub fn validate(config: &Config) -> Result<()> {
    ensure!(
        config.policies.len() <= MAX_POLICIES,
        "最多允许 {MAX_POLICIES} 个策略"
    );
    let mut index = HashMap::new();
    for p in &config.policies {
        ensure!(
            index.insert(p.id.as_str(), p).is_none(),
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
        let mut origin = "";
        for (i, id) in ids.iter().enumerate() {
            ensure!(
                !ids[..i].contains(id),
                "路由 {} 重复绑定策略 {id}",
                route.id
            );
            let p = index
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
            if !p.cors_origin.is_empty() {
                ensure!(
                    origin.is_empty() || origin == p.cors_origin,
                    "路由 {} 指定了多个不同跨域来源",
                    route.id
                );
                origin = &p.cors_origin;
            }
        }
    }
    Ok(())
}
