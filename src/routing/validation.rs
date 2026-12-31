//! Validate a whole candidate together, including cross-resource conflicts.
use super::{bare, normalize_path, specificity};
use crate::model::{
    AffinitySource, Config, HostHeader, MAX_REQUEST_AUTHORITY_BYTES, Route, Service,
};
use anyhow::{Context, Result, bail, ensure};
use axum::http::{HeaderName, HeaderValue, Method, uri::PathAndQuery};
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
};

mod aggregate;
#[cfg(test)]
mod host_tests;
pub(crate) use aggregate::check_admin_port;

fn identifier(id: &str, max: usize) -> bool {
    !matches!(id, "" | "." | "..")
        && id.len() <= max
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}
fn unique<'a>(kind: &str, ids: impl Iterator<Item = &'a str>) -> Result<HashSet<&'a str>> {
    let mut seen = HashSet::new();
    for id in ids {
        ensure!(
            identifier(id, 64),
            "{kind}标识符须为 1 到 64 个字母、数字、点、连字符或下划线，不能为 . 或 .."
        );
        ensure!(seen.insert(id), "{kind}标识符 {id} 重复");
    }
    Ok(seen)
}
fn hostname(host: &str, allow_underscore: bool) -> bool {
    host.parse::<IpAddr>().is_ok()
        || (host.len() <= 253
            && host.split('.').all(|label| {
                (1..=63).contains(&label.len())
                    && !label.starts_with('-')
                    && !label.ends_with('-')
                    && label.bytes().all(|c| {
                        c.is_ascii_alphanumeric() || c == b'-' || (c == b'_' && allow_underscore)
                    })
            }))
}
fn site(host: &str) -> bool {
    host == "*"
        || (host.starts_with('[')
            && host.ends_with(']')
            && bare(host).parse::<std::net::Ipv6Addr>().is_ok())
        || match host.strip_prefix("*.") {
            Some(suffix) => hostname(suffix, false) && suffix.parse::<IpAddr>().is_err(),
            None => hostname(host, false),
        }
}

fn valid_note(note: &str) -> bool {
    note.chars().count() <= 512
        && !note.contains(char::is_control)
        && !note.contains(['\u{2028}', '\u{2029}'])
}

fn valid_host_port(authority: &http::uri::Authority, allow_root_dot: bool) -> bool {
    let value = authority.as_str();
    if value.contains('@') {
        return false;
    }
    let host = authority.host();
    let valid = if host.starts_with('[') {
        host.ends_with(']') && bare(host).parse::<std::net::Ipv6Addr>().is_ok()
    } else {
        let name = if allow_root_dot {
            host.strip_suffix('.').unwrap_or(host)
        } else {
            host
        };
        hostname(name, true)
    };
    valid && (host.len() == value.len() || authority.port_u16().is_some_and(|port| port > 0))
}

fn parse_health_host(value: &str) -> Option<http::uri::Authority> {
    if value.len() > 259 {
        return None;
    }
    let authority = value.parse::<http::uri::Authority>().ok()?;
    valid_host_port(&authority, false).then_some(authority)
}

// Literal hosts need a complete decimal port suffix. Keep the legacy
// healthHost port parsing compatible with stored snapshots.
fn decimal_suffix(authority: &http::uri::Authority) -> bool {
    let suffix = &authority.as_str()[authority.host().len()..];
    suffix.is_empty()
        || suffix
            .strip_prefix(':')
            .is_some_and(|port| !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
}

fn valid_fixed_host(value: &str) -> bool {
    parse_health_host(value).is_some_and(|authority| decimal_suffix(&authority))
}

pub(crate) fn valid_request_authority(authority: &http::uri::Authority) -> bool {
    authority.as_str().len() <= MAX_REQUEST_AUTHORITY_BYTES
        && valid_host_port(authority, true)
        && decimal_suffix(authority)
}

fn check_service(service: &Service) -> Result<()> {
    let id = &service.id;
    ensure!(
        valid_note(&service.note),
        "服务 {id} 备注须为单行且不超过 512 个字符"
    );
    crate::acl::validate(service)?;
    ensure!(
        !service.llm || matches!(service.protocol.as_str(), "http" | "https" | "h2c"),
        "服务 {id} 的 LLM 统计仅适用于 HTTP、HTTPS 或 h2c"
    );
    ensure!(
        (service.max_in_flight == 0 && service.response_idle_ms == 0)
            || matches!(service.protocol.as_str(), "http" | "https" | "h2c"),
        "服务 {id} 的并发和响应空闲限制仅适用于 HTTP、HTTPS 或 h2c"
    );
    ensure!(
        service.max_in_flight <= 1_000_000 && service.response_idle_ms <= 86_400_000,
        "服务 {id} 的 maxInFlight 不能超过 1000000，responseIdleMs 不能超过 86400000"
    );
    let health = &service.health_path;
    let valid = match service.protocol.as_str() {
        "http" | "h2c" | "https" => {
            health.is_empty()
                || (normalize_path(health).is_ok_and(|p| p == *health)
                    && health.parse::<PathAndQuery>().is_ok())
        }
        "tcp" => health.is_empty() || health == "tcp",
        "udp" => health.is_empty(),
        _ => bail!("服务 {id} 协议无效"),
    };
    ensure!(valid, "服务 {id} 探活配置与协议不兼容或路径无效");
    ensure!(
        service.health_host.is_empty()
            || (!health.is_empty()
                && matches!(service.protocol.as_str(), "http" | "https" | "h2c")
                && parse_health_host(&service.health_host).is_some()),
        "服务 {id} 的 healthHost 需同时设置 HTTP 探活路径，主机名或 IP 可附带有效端口"
    );
    let budget = if service.timeout_ms == 0 {
        30_000
    } else {
        service.timeout_ms
    };
    ensure!(
        service.attempt_timeout_ms <= budget,
        "服务 {id} 的单次尝试时限不能大于总时限 {budget} 毫秒"
    );
    ensure!(
        service.server_name.is_empty()
            || (service.protocol == "https" && hostname(&service.server_name, false)),
        "服务 {id} 的 serverName 必须用于 HTTPS 且为合法主机名或 IP"
    );
    ensure!(
        !service.preserve_host || matches!(service.protocol.as_str(), "http" | "https" | "h2c"),
        "服务 {id} 的 preserveHost 仅适用于 HTTP 服务"
    );
    if let Some(header) = service.host_header.as_deref() {
        ensure!(
            matches!(service.protocol.as_str(), "http" | "https" | "h2c"),
            "服务 {id} 的 hostHeader 仅适用于 HTTP、HTTPS 或 h2c"
        );
        ensure!(
            !service.preserve_host,
            "服务 {id} 的 hostHeader 不能与 preserveHost=true 同时使用"
        );
        if let HostHeader::Fixed { value } = header {
            ensure!(
                valid_fixed_host(value),
                "服务 {id} 的 hostHeader.value 须为主机名、IPv4 或方括号 IPv6，可附加 1 至 65535 的十进制端口"
            );
        }
    }
    ensure!(
        service.timeout_ms <= 3_600_000 && service.retries <= 5,
        "服务 {id} 超时上限为 3600000 毫秒，重试次数上限为 5"
    );
    ensure!(
        (1..=256).contains(&service.endpoints.len()),
        "服务 {id} 需要 1 到 256 个节点"
    );
    let mut nodes = HashSet::new();
    for (n, ep) in service.endpoints.iter().enumerate() {
        ensure!(
            hostname(&ep.host, true) && ep.port != 0 && ep.weight <= 1000,
            "服务 {id} 第 {} 个节点的主机、端口或权重无效",
            n + 1
        );
        ensure!(
            nodes.insert(ep.identity()),
            "服务 {id} 第 {} 个节点重复",
            n + 1
        );
    }
    Ok(())
}

fn valid_prefix(prefix: &str) -> bool {
    (prefix == "/" || !prefix.ends_with('/'))
        && normalize_path(prefix).is_ok_and(|p| p == prefix)
        && prefix.parse::<PathAndQuery>().is_ok()
}

fn http_conditions(r: &Route) -> Result<()> {
    ensure!(
        valid_prefix(&r.path_prefix),
        "路由 {} 的 pathPrefix 必须是规范路径，除根外不能以 / 结尾",
        r.id
    );
    ensure!(
        r.methods.len() <= 32 && r.headers.len() <= 32 && r.query.len() <= 32,
        "路由 {} 的条件过多",
        r.id
    );
    let mut methods = HashSet::new();
    for method in &r.methods {
        ensure!(
            method.len() <= 32
                && method.parse::<Method>().is_ok()
                && !method.bytes().any(|b| b.is_ascii_lowercase())
                && methods.insert(method),
            "路由 {} 的 HTTP 方法须大写且不能重复",
            r.id
        );
    }
    let mut headers = HashSet::new();
    for (key, value) in &r.headers {
        ensure!(
            key.len() <= 128
                && HeaderName::from_bytes(key.as_bytes()).is_ok_and(|name| headers.insert(name))
                && value.len() <= 4096
                && HeaderValue::from_str(value).is_ok(),
            "路由 {} 的 Header 条件无效或重复",
            r.id
        );
    }
    for (key, value) in &r.query {
        ensure!(
            !key.is_empty()
                && key.len() <= 512
                && value.len() <= 4096
                && !key.contains(char::is_control)
                && !value.contains(char::is_control),
            "路由 {} 的查询条件无效",
            r.id
        );
    }
    Ok(())
}

fn redirect(target: &str) -> bool {
    if target.is_empty()
        || target.len() > 8192
        || target.contains('\\')
        || !target.bytes().all(|b| b.is_ascii_graphic())
    {
        return false;
    }
    if target.starts_with('/') {
        return !target.starts_with("//")
            && normalize_path(target.split(['?', '#']).next().unwrap_or_default()).is_ok();
    }
    (target.starts_with("https://") || target.starts_with("http://"))
        && url::Url::parse(target).is_ok_and(|url| {
            url.has_host() && url.username().is_empty() && url.password().is_none()
        })
}
fn mount(path: &str) -> bool {
    path.len() <= 1024
        && !path.contains(['\\', ':'])
        && !path.contains(char::is_control)
        && path
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && part.len() <= 255)
}

fn check_route(r: &Route, proto: &str, services: &HashMap<&str, &str>) -> Result<()> {
    let id = &r.id;
    let web = matches!(proto, "http" | "https");
    ensure!(
        valid_note(&r.note),
        "路由 {id} 备注须为单行且不超过 512 个字符"
    );
    ensure!(
        !r.exact_path || (web && r.action != "ai"),
        "路由 {id} 的 exactPath 仅用于 HTTP 代理、聚合、静态站点或重定向"
    );
    ensure!(
        (r.action == "aggregate") == r.aggregate.is_some(),
        "路由 {id} 必须且只能在聚合动作下配置 aggregate"
    );
    if !r.canary_service_id.is_empty() || r.canary_percent != 0 {
        ensure!(
            web && r.action == "proxy",
            "路由 {id} 仅 HTTP 代理支持灰度分流"
        );
        ensure!(
            !r.canary_service_id.is_empty() && (1..=100).contains(&r.canary_percent),
            "路由 {id} 需要同时指定灰度服务和 1 至 100 的灰度百分比"
        );
        ensure!(
            r.canary_service_id != r.service_id,
            "路由 {id} 的灰度服务不能与主服务相同"
        );
        let canary = services
            .get(r.canary_service_id.as_str())
            .with_context(|| format!("路由 {id} 引用的灰度服务 {} 不存在", r.canary_service_id))?;
        ensure!(
            matches!(*canary, "http" | "https" | "h2c"),
            "路由 {id} 的灰度服务需要 HTTP、HTTPS 或 h2c"
        );
    }
    if let Some(affinity) = r.affinity {
        ensure!(
            web && r.action == "proxy",
            "路由 {id} 的 affinity 仅适用于 HTTP 或 HTTPS 监听的代理路由"
        );
        match affinity.source {
            AffinitySource::ClientIp => ensure!(
                affinity.sticky || r.canary_percent > 0,
                "路由 {id} 使用 clientIp 时需要启用灰度分流或节点保持"
            ),
            AffinitySource::Consumer => {
                // Service ACLs must run before authentication. Only a fixed
                // service may be chosen before the consumer is known.
                ensure!(
                    affinity.sticky,
                    "路由 {id} 使用 consumer 时必须启用节点保持"
                );
                ensure!(
                    matches!(r.canary_percent, 0 | 100),
                    "路由 {id} 使用 consumer 时仅允许关闭灰度或 100% 切换，部分灰度请使用 clientIp"
                );
            }
        }
    }
    if !r.rewrite_prefix.is_empty() {
        ensure!(
            web && r.action == "proxy" && !r.strip_prefix,
            "路由 {id} 的 rewritePrefix 仅用于 HTTP 代理，不能与 stripPrefix 同时启用"
        );
        ensure!(
            valid_prefix(&r.rewrite_prefix),
            "路由 {id} 的 rewritePrefix 必须是规范路径，除根外不能以 / 结尾"
        );
    }
    ensure!(
        r.redirect_code == 0
            || (r.action == "redirect" && matches!(r.redirect_code, 301 | 302 | 303 | 307 | 308)),
        "路由 {id} 的 redirectCode 仅用于重定向，支持 301、302、303、307 或 308"
    );
    ensure!(
        !r.redirect_keep_query
            || (r.action == "redirect"
                && r.redirect.starts_with('/')
                && !r.redirect.starts_with("//")
                && !r.redirect.contains(['?', '#'])),
        "路由 {id} 的 redirectKeepQuery 仅用于重定向到不含查询串和片段的站内绝对路径"
    );
    if web || proto == "tls" {
        ensure!(site(&r.host), "路由 {id} 需要明确的域名、单标签泛域名或 *");
    } else {
        ensure!(
            matches!(r.host.as_str(), "" | "*"),
            "路由 {id} 不能为 TCP 或 UDP 指定域名"
        );
    }
    if web {
        http_conditions(r)?;
    } else {
        ensure!(
            r.action == "proxy"
                && matches!(r.path_prefix.as_str(), "" | "/")
                && !r.strip_prefix
                && r.methods.is_empty()
                && r.headers.is_empty()
                && r.query.is_empty()
                && r.policy_ids.is_empty(),
            "四层路由 {id} 仅支持直接代理，不能使用 HTTP 条件、改写或策略"
        );
    }
    ensure!(
        r.idle_seconds <= 31_536_000,
        "路由 {id} 的会话空闲时限不能超过一年"
    );
    match r.action.as_str() {
        "proxy" => {
            ensure!(
                r.mount.is_empty() && !r.spa && r.redirect.is_empty(),
                "路由 {id} 不能同时配置代理与其他动作"
            );
            let upstream = services
                .get(r.service_id.as_str())
                .context(format!("路由 {id} 引用的服务 {} 不存在", r.service_id))?;
            ensure!(
                match proto {
                    "http" | "https" => matches!(*upstream, "http" | "https" | "h2c"),
                    "udp" => *upstream == "udp",
                    _ => *upstream == "tcp",
                },
                "路由 {id} 的监听器和上游服务协议不兼容"
            );
        }
        "aggregate" => aggregate::check_parent(r)?,
        "ai" => ensure!(
            web && r.service_id.is_empty()
                && r.mount.is_empty()
                && !r.spa
                && !r.strip_prefix
                && r.redirect.is_empty()
                && r.query.is_empty()
                && (r.methods.is_empty()
                    || r.methods
                        .iter()
                        .any(|m| matches!(m.as_str(), "GET" | "POST"))),
            "路由 {id} 的 AI 动作须使用 HTTP(S) 并允许 GET 或 POST，不能混用查询条件、其他动作或路径改写"
        ),
        "static" => ensure!(
            web && mount(&r.mount) && r.service_id.is_empty() && r.redirect.is_empty(),
            "路由 {id} 静态目录必须在站点根目录下，且不能同时指定代理或重定向"
        ),
        "redirect" => ensure!(
            web && redirect(&r.redirect)
                && r.service_id.is_empty()
                && r.mount.is_empty()
                && !r.spa
                && !r.strip_prefix,
            "路由 {id} 需要合法的 HTTP(S) 地址或站内绝对路径，不能混用其他动作"
        ),
        _ => bail!("路由 {id} 的动作不受支持"),
    }
    Ok(())
}

// Equal-ranked rules can coexist only if some condition excludes one of them.
fn overlaps(a: &Route, b: &Route) -> bool {
    (a.methods.is_empty()
        || b.methods.is_empty()
        || a.methods.iter().any(|m| b.methods.contains(m)))
        && !a
            .query
            .iter()
            .any(|(k, v)| b.query.get(k).is_some_and(|other| other != v))
        && !a.headers.iter().any(|(k, v)| {
            b.headers
                .iter()
                .any(|(key, value)| key.eq_ignore_ascii_case(k) && value != v)
        })
}

pub fn validate(config: &Config) -> Result<()> {
    ensure!(
        config.listeners.len() <= 1024
            && config.services.len() <= 4096
            && config.routes.len() <= 32768
            && config.certificates.len() <= 4096
            && config.policies.len() <= 4096,
        "配置资源超限，请减少监听器、服务、路由、策略或证书数量"
    );
    unique("监听器", config.listeners.iter().map(|l| l.id.as_str()))?;
    unique("服务", config.services.iter().map(|s| s.id.as_str()))?;
    unique("路由", config.routes.iter().map(|r| r.id.as_str()))?;
    let certificates = unique("证书", config.certificates.iter().map(|c| c.id.as_str()))?;
    let policies = unique("策略", config.policies.iter().map(|p| p.id.as_str()))?;

    for cert in &config.certificates {
        ensure!(
            cert.cert_file != cert.key_file
                && [&cert.cert_file, &cert.key_file]
                    .iter()
                    .all(|file| identifier(file, 255) && !file.starts_with('.')),
            "证书 {} 只能引用证书根目录下的两个独立文件名",
            cert.id
        );
    }
    let mut listeners = HashMap::new();
    let mut sockets: Vec<(bool, u16, IpAddr, &str)> = vec![];
    for l in &config.listeners {
        crate::acl::validate_trusted_proxies(l)?;
        let id = &l.id;
        ensure!(
            matches!(
                l.protocol.as_str(),
                "http" | "https" | "tcp" | "udp" | "tls"
            ),
            "监听器 {id} 协议无效"
        );
        ensure!(
            l.port != 0 && l.max_connections <= 1_000_000,
            "监听器 {id} 端口或连接上限无效"
        );
        let bind = l
            .bind
            .parse::<IpAddr>()
            .with_context(|| format!("监听器 {id} 必须绑定 IPv4 或 IPv6 地址"))?
            .to_canonical();
        let udp = l.protocol == "udp";
        for &(prev_udp, port, prev, other) in &sockets {
            if prev_udp != udp || port != l.port {
                continue;
            }
            let conflict = bind == prev
                || (bind.is_unspecified() && (bind.is_ipv6() || prev.is_ipv4()))
                || (prev.is_unspecified() && (prev.is_ipv6() || bind.is_ipv4()));
            ensure!(!conflict, "监听器 {id} 与 {other} 在端口 {port} 冲突");
        }
        sockets.push((udp, l.port, bind, id));
        ensure!(
            (l.protocol == "https") != l.certificate_ids.is_empty(),
            "监听器 {id} 只有 HTTPS 必须绑定证书"
        );
        for cert in unique("证书引用", l.certificate_ids.iter().map(String::as_str))? {
            ensure!(
                certificates.contains(cert),
                "监听器 {id} 引用了不存在的证书 {cert}"
            );
        }
        listeners.insert(id.as_str(), l.protocol.as_str());
    }

    let mut services = HashMap::new();
    for s in &config.services {
        check_service(s)?;
        services.insert(s.id.as_str(), s.protocol.as_str());
    }

    let mut groups = HashMap::new();
    for r in &config.routes {
        let proto = listeners
            .get(r.listener_id.as_str())
            .with_context(|| format!("路由 {} 引用的监听器 {} 不存在", r.id, r.listener_id))?;
        check_route(r, proto, &services)?;
        for policy in unique("策略引用", r.policy_ids.iter().map(String::as_str))? {
            ensure!(
                policies.contains(policy),
                "路由 {} 引用的策略 {policy} 不存在",
                r.id
            );
        }
        let mut host = bare(&r.host).to_ascii_lowercase();
        if host.is_empty() {
            host.push('*');
        }
        let web = matches!(*proto, "http" | "https");
        ensure!(
            web || !r.request_id,
            "路由 {} 的 requestId 仅适用于 HTTP 或 HTTPS 监听",
            r.id
        );
        let key = (
            &r.listener_id,
            host,
            if web { r.path_prefix.as_str() } else { "/" },
            r.exact_path,
            specificity(r),
            if web { r.priority } else { 0 },
        );
        let peers = groups.entry(key).or_insert_with(Vec::<&Route>::new);
        ensure!(
            peers.len() < 256,
            "路由 {} 同级条件过多，请拆分路径或指定优先级",
            r.id
        );
        for peer in peers.iter() {
            ensure!(
                !overlaps(peer, r),
                "路由 {} 与 {} 的匹配条件重叠，请调整条件或优先级",
                r.id,
                peer.id
            );
        }
        peers.push(r);
    }
    aggregate::validate(config)?;
    crate::ai::validate(config)
}

#[cfg(test)]
mod affinity_tests {
    use super::*;
    use crate::model::Affinity;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn affinity_is_optional_and_configured_sources_are_explicit() {
        for value in [json!({}), json!({"affinity": null})] {
            let route: Route = from_value(value).unwrap();
            assert_eq!(route.affinity, None);
            assert!(to_value(route).unwrap().get("affinity").is_none());
        }
        let route: Route = from_value(json!({"affinity": {"source": "clientIp"}})).unwrap();
        assert_eq!(
            to_value(&route).unwrap()["affinity"],
            json!({"source": "clientIp", "sticky": false})
        );
        let fields = json!({"source":"consumer","sticky":true});
        let route: Route = from_value(json!({"affinity":fields})).unwrap();
        assert_eq!(to_value(route).unwrap()["affinity"], fields);
        for invalid in [
            json!({}),
            json!(["clientIp", true]),
            json!({"source":{"clientIp":null}}),
            json!({"sticky":true}),
            json!({"source":"header"}),
            json!({"source":"clientIp", "sticky":null}),
            json!({"source":"clientIp", "sticky":"true"}),
            json!({"source":"clientIp", "header":"x-user"}),
        ] {
            assert!(
                from_value::<Route>(json!({"affinity":invalid})).is_err(),
                "{invalid}"
            );
        }
    }

    fn route(source: AffinitySource, sticky: bool, percent: u8) -> Route {
        Route {
            id: "orders".into(),
            host: "*".into(),
            action: "proxy".into(),
            path_prefix: "/".into(),
            service_id: "stable".into(),
            canary_service_id: if percent == 0 { "" } else { "trial" }.into(),
            canary_percent: percent,
            affinity: Some(Affinity { source, sticky }),
            ..Default::default()
        }
    }

    #[test]
    fn affinity_accepts_only_supported_http_proxy_combinations() {
        let services = HashMap::from([("stable", "h2c"), ("trial", "https")]);
        for source in [AffinitySource::ClientIp, AffinitySource::Consumer] {
            for sticky in [false, true] {
                for percent in [0, 1, 50, 99, 100, 101] {
                    let r = route(source, sticky, percent);
                    let expected = match source {
                        AffinitySource::ClientIp => percent <= 100 && (sticky || percent > 0),
                        AffinitySource::Consumer => sticky && matches!(percent, 0 | 100),
                    };
                    for protocol in ["http", "https"] {
                        assert_eq!(
                            check_route(&r, protocol, &services).is_ok(),
                            expected,
                            "{protocol} {source:?} {sticky} {percent}"
                        );
                    }
                }
            }
        }
        let mut r = route(AffinitySource::ClientIp, true, 0);
        for protocol in ["tcp", "udp", "tls"] {
            let error = check_route(&r, protocol, &services).unwrap_err();
            assert!(error.to_string().contains("affinity"));
        }
        for action in ["ai", "static", "redirect"] {
            r.action = action.into();
            let error = check_route(&r, "http", &services).unwrap_err();
            assert!(error.to_string().contains("affinity"));
        }
    }
}

#[cfg(test)]
mod probe_tests {
    use super::*;

    #[test]
    fn virtual_host_and_per_attempt_deadlines_are_checked_at_publication() {
        let mut service = Service {
            id: "app".into(),
            protocol: "https".into(),
            health_path: "/health".into(),
            endpoints: vec![crate::model::Endpoint {
                host: "app".into(),
                port: 443,
                ..Default::default()
            }],
            ..Default::default()
        };
        for value in [
            "",
            "app_web",
            "internal.test:8080",
            "127.0.0.1",
            "[2001:db8::5]:443",
        ] {
            service.health_host = value.into();
            check_service(&service).unwrap();
        }
        for value in [
            "user@host",
            "bad host",
            "host:",
            "h:0",
            "x:abc",
            "x:65536",
            "https://a",
            "::1",
            "[bad]",
            "app/health",
            "x\r\n",
        ] {
            service.health_host = value.into();
            assert!(check_service(&service).is_err(), "{value:?}");
        }
        service.health_host = "app".into();
        service.health_path.clear();
        assert!(check_service(&service).is_err());
        service.health_host.clear();
        service.attempt_timeout_ms = 30_001;
        assert!(check_service(&service).is_err());
        service.timeout_ms = 30_001;
        check_service(&service).unwrap();
    }
}
