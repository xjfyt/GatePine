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

fn valid_note(note: &str) -> bool {
    note.chars().count() <= 512
        && !note.contains(char::is_control)
        && !note.contains(['\u{2028}', '\u{2029}'])
}

fn valid_key_env(env: &str) -> bool {
    env.len() <= 128
        && env.strip_prefix("GATEPINE_KEY_").is_some_and(|suffix| {
            !suffix.is_empty()
                && suffix
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
}

fn check_consumers(policy: &Policy) -> Result<()> {
    let id = &policy.id;
    ensure!(
        policy.api_key_env.is_empty(),
        "策略 {id} 不可混用调用方和单个 API 密钥"
    );
    ensure!(
        policy.consumers.len() <= 64,
        "策略 {id} 最多允许 64 个调用方"
    );
    let mut ids = HashSet::new();
    let mut keys = HashSet::new();
    for c in &policy.consumers {
        ensure!(
            (1..=64).contains(&c.id.len())
                && !matches!(c.id.as_str(), "." | "..")
                && c.id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
                && ids.insert(&c.id),
            "策略 {id} 调用方标识无效或重复"
        );
        ensure!(
            valid_note(&c.note),
            "策略 {id} 调用方 {} 备注须为单行且不超过 512 个字符",
            c.id
        );
        ensure!(
            (1..=4).contains(&c.key_envs.len())
                && c.key_envs
                    .iter()
                    .all(|name| valid_key_env(name) && keys.insert(name)),
            "策略 {id} 调用方 {} 需 1 至 4 个合法 GATEPINE_KEY_ 引用，且策略内不得重复",
            c.id
        );
        ensure!(
            c.max_concurrency <= 1_000_000,
            "策略 {id} 调用方 {} 最大并发数超出上限",
            c.id
        );
        ensure!(
            c.rpm <= 1_000_000,
            "策略 {id} 调用方 {} 每分钟请求数超出上限",
            c.id
        );
        let mut aliases = HashSet::new();
        ensure!(
            c.models.len() <= 128
                && c.models
                    .iter()
                    .all(|alias| crate::ai::valid_alias(alias) && aliases.insert(alias)),
            "策略 {id} 调用方 {} 最多允许 128 个有效且不重复的模型别名",
            c.id
        );
    }
    Ok(())
}

fn check(policy: &Policy) -> Result<()> {
    let id = &policy.id;
    if !policy.consumers.is_empty() {
        check_consumers(policy)?;
    }
    ensure!(
        valid_note(&policy.note),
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
    ensure!(
        policy.api_key_env.is_empty() || valid_key_env(&policy.api_key_env),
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
    ensure!(
        config
            .policies
            .iter()
            .map(|p| p.consumers.len())
            .sum::<usize>()
            <= 1024,
        "所有策略合计最多允许 1024 个调用方"
    );
    let mut index = HashMap::new();
    for p in &config.policies {
        ensure!(
            index.insert(p.id.as_str(), (p, check_cors(p)?)).is_none(),
            "重复策略 {}",
            p.id
        );
        check(p)?;
        if let Some(plugin) = &p.plugin {
            crate::plugins::validate(plugin)?;
        }
    }
    for route in &config.routes {
        let ids = &route.policy_ids;
        ensure!(
            ids.len() <= MAX_PER_ROUTE,
            "路由 {} 最多绑定 {MAX_PER_ROUTE} 个策略",
            route.id
        );
        let mut key = "";
        let mut has_consumers = false;
        let mut has_plugin = false;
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
            // Removal is already forbidden by headers_ok. A replacement would
            // bypass the same-site target and add a Location even on 400/414.
            ensure!(
                !route.redirect_keep_query
                    || !p
                        .response_headers
                        .keys()
                        .any(|k| k.eq_ignore_ascii_case("location")),
                "路由 {} 已启用 redirectKeepQuery，策略 {id} 不能覆盖响应头 Location",
                route.id
            );
            if let Some(binding) = &p.plugin {
                ensure!(!has_plugin, "路由 {} 仅允许一个本机插件", route.id);
                ensure!(
                    route.action != "ai" || binding.credential != "bearer",
                    "AI 路由 {} 不允许向插件转交 Bearer，请使用已认证的调用方标识",
                    route.id
                );
                has_plugin = true;
            }
            if !p.consumers.is_empty() {
                ensure!(
                    !has_consumers && key.is_empty(),
                    "路由 {} 不能绑定多组调用方或混用单个 API 密钥",
                    route.id
                );
                has_consumers = true;
            }
            if !p.api_key_env.is_empty() {
                ensure!(
                    !has_consumers,
                    "路由 {} 不能混用调用方和单个 API 密钥",
                    route.id
                );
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
        ensure!(
            !uses_consumer_affinity(route) || has_consumers,
            "路由 {} 按调用方保持节点需要绑定一个含调用方的认证策略",
            route.id
        );
    }
    Ok(())
}
