//! A service opts in by listing the exact resources available to aggregation.
//! Check all such services, even if no current route uses them.
use super::valid_prefix;
use crate::model::{Aggregate, Config, Policy, Route, Service};
use anyhow::{Context, Result, ensure};
use rustls::pki_types::ServerName;
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
};

#[cfg(test)]
mod tests;

fn path(value: &str) -> bool {
    value.len() <= 256
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'-' | b'.' | b'_' | b'~'))
        && valid_prefix(value)
}

pub(super) fn check_parent(route: &Route) -> Result<()> {
    let id = &route.id;
    // The common route checks have already validated the site syntax, HTTP
    // listener and conflicts with canary, affinity, rewrite and redirectCode.
    ensure!(
        !route.host.contains('*')
            && route.exact_path
            && path(&route.path_prefix)
            && route.methods == ["GET"]
            && route.headers.is_empty()
            && route.query.is_empty(),
        "聚合路由 {id} 需要精确主机名或 IP、256 字节内的固定路径和单一 GET，不能附带请求头或查询条件"
    );
    ensure!(
        route.service_id.is_empty()
            && !route.strip_prefix
            && route.mount.is_empty()
            && !route.spa
            && route.redirect.is_empty()
            && route.idle_seconds == 0,
        "聚合路由 {id} 不能指定单一服务、剥离路径、静态站点、重定向或四层空闲时限"
    );
    Ok(())
}

fn unicast(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(v4) => (1..224).contains(&v4.octets()[0]),
        IpAddr::V6(v6) => !v6.is_unspecified() && !v6.is_multicast(),
    }
}

fn check_service(service: &Service, tcp_ports: &HashSet<u16>) -> Result<()> {
    let id = &service.id;
    ensure!(
        (service.protocol == "http"
            || (service.protocol == "https"
                && ServerName::try_from(service.server_name.as_str()).is_ok()))
            && !service.llm
            && !service.preserve_host
            && service.host_header.is_none()
            && service.retries == 0,
        "服务 {id} 配置 aggregatePaths 时仅支持 HTTP 或已指定有效 serverName 的 HTTPS，须关闭 llm、preserveHost 和重试，不能指定 hostHeader"
    );
    let paths = &service.aggregate_paths;
    ensure!(
        paths.len() <= 16,
        "服务 {id} 的 aggregatePaths 最多允许 16 项"
    );
    for (i, value) in paths.iter().enumerate() {
        ensure!(
            path(value) && !paths[..i].contains(value),
            "服务 {id} 的 aggregatePaths 第 {} 项不是 256 字节内的规范固定路径或与已有项重复",
            i + 1
        );
    }
    for (i, endpoint) in service.endpoints.iter().enumerate() {
        ensure!(
            endpoint.host.parse::<IpAddr>().is_ok_and(unicast),
            "聚合服务 {id} 第 {} 个节点必须使用固定单播 IP",
            i + 1
        );
        ensure!(
            !tcp_ports.contains(&endpoint.port),
            "聚合服务 {id} 不能使用业务 TCP 监听端口 {}",
            endpoint.port
        );
    }
    Ok(())
}

// The admin listener is instance-local and absent from offline simulations.
pub(crate) fn check_admin_port(config: &Config, port: u16) -> Result<()> {
    for service in &config.services {
        ensure!(
            service.aggregate_paths.is_empty()
                || service
                    .endpoints
                    .iter()
                    .all(|endpoint| endpoint.port != port),
            "聚合服务 {} 不能使用管理端口 {port}",
            service.id
        );
    }
    Ok(())
}

fn check_sources(
    id: &str,
    aggregate: &Aggregate,
    services: &HashMap<&str, &Service>,
) -> Result<()> {
    ensure!(
        (50..=5000).contains(&aggregate.timeout_ms),
        "聚合路由 {id} 的 timeoutMs 须为 50 至 5000 毫秒"
    );
    let sources = &aggregate.sources;
    ensure!(
        (2..=4).contains(&sources.len()) && sources.iter().any(|s| s.required),
        "聚合路由 {id} 需要 2 至 4 个源，至少一个为必需源"
    );
    for (i, source) in sources.iter().enumerate() {
        let name = &source.name;
        ensure!(
            (1..=32).contains(&name.len())
                && name.as_bytes()[0].is_ascii_lowercase()
                && name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "聚合路由 {id} 第 {} 个源的名称须以小写字母开头，仅含小写字母、数字或下划线，最多 32 个字符",
            i + 1
        );
        ensure!(
            !sources[..i].iter().any(|other| {
                other.name == source.name
                    || (other.service_id == source.service_id && other.path == source.path)
            }),
            "聚合路由 {id} 的源 {name} 重复使用名称或相同服务的同一路径"
        );
        let service = services
            .get(source.service_id.as_str())
            .with_context(|| format!("聚合路由 {id} 的源 {name} 引用的服务不存在"))?;
        ensure!(
            service.aggregate_paths.contains(&source.path),
            "聚合路由 {id} 的源 {name} 路径未列入服务 {} 的 aggregatePaths",
            service.id
        );
    }
    Ok(())
}

fn changes_protected_headers(policy: &Policy) -> bool {
    let protected = [
        "content-type",
        "cache-control",
        "content-length",
        "content-encoding",
        "transfer-encoding",
    ];
    policy
        .response_headers
        .keys()
        .chain(&policy.remove_response_headers)
        .any(|name| protected.iter().any(|key| name.eq_ignore_ascii_case(key)))
}

fn check_policies(
    route: &Route,
    timeout_ms: u64,
    policies: &HashMap<&str, (&Policy, bool)>,
) -> Result<()> {
    let id = &route.id;
    let mut authenticated = false;
    for policy_id in &route.policy_ids {
        let &(policy, changes_response) = policies
            .get(policy_id.as_str())
            .with_context(|| format!("聚合路由 {id} 引用的策略 {policy_id} 不存在"))?;
        authenticated |= !policy.api_key_env.is_empty() || !policy.consumers.is_empty();
        ensure!(
            policy.request_headers.is_empty() && policy.remove_request_headers.is_empty(),
            "聚合路由 {id} 的策略 {policy_id} 不能改写或移除请求头"
        );
        ensure!(
            !changes_response,
            "聚合路由 {id} 的策略 {policy_id} 不能改写或移除内容类型、缓存、长度、编码或分块响应头"
        );
        if let Some(plugin) = &policy.plugin {
            ensure!(
                plugin.effective_timeout_ms() < timeout_ms,
                "聚合路由 {id} 的策略 {policy_id} 插件有效超时必须小于父级时限 {timeout_ms} 毫秒"
            );
        }
    }
    ensure!(
        authenticated,
        "聚合路由 {id} 须绑定包含 API 密钥或调用方的策略"
    );
    Ok(())
}

pub(super) fn validate(config: &Config) -> Result<()> {
    let mut tcp_ports: Option<HashSet<u16>> = None;
    for service in config
        .services
        .iter()
        .filter(|s| !s.aggregate_paths.is_empty())
    {
        let ports = tcp_ports.get_or_insert_with(|| {
            config
                .listeners
                .iter()
                .filter(|l| l.protocol != "udp")
                .map(|l| l.port)
                .collect()
        });
        check_service(service, ports)?;
    }
    let mut routes = config
        .routes
        .iter()
        .filter_map(|r| r.aggregate.as_deref().map(|a| (r, a)))
        .peekable();
    if routes.peek().is_none() {
        return Ok(());
    }
    let services = config.services.iter().map(|s| (s.id.as_str(), s)).collect();
    // A large shared policy only needs one header scan across all routes.
    let policies = config
        .policies
        .iter()
        .map(|p| (p.id.as_str(), (p, changes_protected_headers(p))))
        .collect();
    for (route, aggregate) in routes {
        check_sources(&route.id, aggregate, &services)?;
        check_policies(route, aggregate.timeout_ms, &policies)?;
    }
    Ok(())
}
