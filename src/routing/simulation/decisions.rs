//! Only deterministic checks run here. Never load keys or apply live limiters.
use super::redirect_code;
use crate::{
    acl::{self, Acl, TrustedProxies},
    affinity::Key,
    model::{AffinitySource, Config, Listener, Policy, Route},
    policy,
    routing::redirect,
};
use anyhow::{Context, Result};
use axum::{
    extract::Request,
    http::{StatusCode, header},
};
use serde::Serialize;
use std::net::{IpAddr, SocketAddr};

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum Access {
    Allow,
    Deny,
    Unknown,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Source<'a> {
    name: &'a str,
    service_id: &'a str,
    path: &'a str,
    required: bool,
    access: Access,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Branch<'a> {
    service_id: &'a str,
    percent: u8,
    outcome: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<u16>,
    reasons: Vec<String>,
    online_checks: Vec<&'static str>,
}

impl Branch<'_> {
    fn stop(&mut self, outcome: &'static str, status: Option<u16>, reason: impl Into<String>) {
        self.outcome = outcome;
        self.status = status;
        self.reasons.push(reason.into());
    }

    fn unknown(&mut self) {
        self.stop("unknown", None, "需要填写直接连接 IP 才能判断来源");
    }

    fn check_acl(
        &mut self,
        peer: Option<IpAddr>,
        web: bool,
        label: &str,
        allow: &[String],
        deny: &[String],
    ) -> Result<Access> {
        if allow.is_empty() && deny.is_empty() {
            return Ok(Access::Allow);
        }
        let Some(ip) = peer else {
            // A failed trusted chain already has a definitive HTTP status.
            if self.outcome == "pass" {
                self.unknown();
            }
            return Ok(Access::Unknown);
        };
        if Acl::from_rules(allow, deny)
            .context("来源规则无效")?
            .allows(ip)
        {
            self.reasons.push(format!("{label} 的来源检查通过"));
            Ok(Access::Allow)
        } else {
            self.stop("deny", web.then_some(403), format!("{label} 拒绝此来源"));
            Ok(Access::Deny)
        }
    }

    fn check_service(
        &mut self,
        cfg: &Config,
        peer: Option<IpAddr>,
        web: bool,
        id: &str,
    ) -> Result<Access> {
        let service = cfg
            .services
            .iter()
            .find(|s| s.id == id)
            .context("服务不存在")?;
        self.check_acl(
            peer,
            web,
            &format!("服务 {id}"),
            &service.allow_ips,
            &service.deny_ips,
        )
    }

    fn policies(
        &mut self,
        route: &Route,
        rules: &[&Policy],
        req: &Request,
        peer: Option<IpAddr>,
    ) -> Result<()> {
        // This is the order of Policies::apply across the entire policy chain.
        for p in rules {
            self.check_acl(
                peer,
                true,
                &format!("策略 {}", p.id),
                &p.allow_ips,
                &p.deny_ips,
            )?;
            if self.outcome != "pass" {
                return Ok(());
            }
        }
        if rules.iter().any(|p| p.rate_per_second > 0) {
            self.online_checks.push("策略当前的每秒请求额度");
        }
        if let Some(limit) = rules
            .iter()
            .map(|p| p.max_body_bytes)
            .filter(|n| *n > 0)
            .min()
        {
            if let Some(length) = req.headers().get(header::CONTENT_LENGTH) {
                let Some(n) = length.to_str().ok().and_then(|v| v.parse::<u64>().ok()) else {
                    self.stop("deny", Some(400), "声明的正文长度无效");
                    return Ok(());
                };
                if n > limit as u64 {
                    self.stop("deny", Some(413), "声明的正文长度超过策略上限");
                    return Ok(());
                }
            }
            self.online_checks.push("实际传输的正文大小");
        }
        if let Some(p) = rules
            .iter()
            .find(|p| !p.cors_origin.is_empty() || !p.cors_origins.is_empty())
        {
            if let Some(status) = policy::simulate_cors(req, route, p) {
                if status == StatusCode::NO_CONTENT {
                    self.stop("preflight", Some(204), "跨域预检在网关完成，不鉴权、不回源");
                } else {
                    self.stop("deny", Some(status.as_u16()), "跨域预检未通过");
                }
                return Ok(());
            }
            if let Some(allowed) = policy::simulate_origin(req.headers(), p) {
                self.reasons.push(
                    if allowed {
                        "响应允许该跨域来源"
                    } else {
                        "响应不授予该来源跨域读取权限，请求仍可继续"
                    }
                    .into(),
                );
            }
        }
        if rules.iter().any(|p| !p.api_key_env.is_empty()) {
            self.online_checks.push("业务密钥鉴权");
        }
        if rules.iter().any(|p| !p.consumers.is_empty()) {
            self.online_checks.push("调用方凭据、权限与实时额度");
        }
        if rules
            .iter()
            .any(|p| !p.request_headers.is_empty() || !p.remove_request_headers.is_empty())
        {
            self.online_checks.push("请求头变更与实际传输头兼容性");
        }
        if rules.iter().any(|p| p.plugin.is_some()) {
            self.online_checks.push("外部插件的可用性与授权决定");
        }
        if rules
            .iter()
            .any(|p| !p.response_headers.is_empty() || !p.remove_response_headers.is_empty())
        {
            self.online_checks.push("响应头变更与实际响应兼容性");
        }
        Ok(())
    }
}

pub(super) struct Decision<'a> {
    pub source: &'static str,
    pub branches: Vec<Branch<'a>>,
    pub candidate_service_id: Option<&'a str>,
    pub sources: Vec<Source<'a>>,
}

// Use only the peer resolved for this sample. The candidate precedes the
// trial ACL and route policies, which can reject it but never redirect it.
fn candidate(route: &Route, peer: Option<IpAddr>) -> Option<&str> {
    if route.canary_percent == 0 || route.affinity?.source != AffinitySource::ClientIp {
        return None;
    }
    let peer = peer?;
    if route.canary_percent == 100
        || Key::client_ip(&route.id, peer).bucket() < route.canary_percent
    {
        Some(&route.canary_service_id)
    } else {
        Some(&route.service_id)
    }
}

pub(super) fn evaluate<'a>(
    cfg: &Config,
    listener: &Listener,
    route: &'a Route,
    mut peer: Option<IpAddr>,
    req: &Request,
    raw_query: Option<&str>,
) -> Result<Decision<'a>> {
    let web = matches!(listener.protocol.as_str(), "http" | "https");
    let mut primary = Branch {
        service_id: &route.service_id,
        percent: 100 - route.canary_percent,
        outcome: "pass",
        status: None,
        reasons: Vec::new(),
        online_checks: Vec::new(),
    };
    if matches!(listener.protocol.as_str(), "https" | "tls") {
        primary.online_checks.push("TLS 握手、证书与 SNI");
    }
    let trusted = &listener.trusted_proxies;
    let source = match peer {
        None => {
            if !trusted.is_empty() {
                primary.unknown();
            }
            "unknown"
        }
        Some(ip)
            if trusted
                .iter()
                .filter_map(|s| acl::parse(s))
                .any(|network| network.contains(&ip.to_canonical())) =>
        {
            match TrustedProxies::compile(listener)?.resolve(SocketAddr::new(ip, 0), req.headers())
            {
                Ok(resolved) => {
                    peer = Some(resolved.ip());
                    primary
                        .reasons
                        .push("直连对端可信，按转发链确认来源".into());
                    "forwarded"
                }
                Err(status) => {
                    peer = None;
                    primary.stop(
                        "deny",
                        Some(status.as_u16()),
                        "可信代理缺少有效的转发链，或转发链超过限制",
                    );
                    "invalid"
                }
            }
        }
        Some(_) => {
            if web && req.headers().contains_key("x-forwarded-for") {
                primary
                    .reasons
                    .push("直连对端不在可信代理范围，忽略转发链".into());
            }
            "direct"
        }
    };
    if primary.outcome == "pass" && route.action == "proxy" {
        primary.check_service(cfg, peer, web, &route.service_id)?;
    }
    let mut sources = Vec::new();
    if let Some(plan) = &route.aggregate {
        // Explain all source ACLs independently, even after the parent is denied.
        // An optional source can be unavailable, but cannot bypass its ACL.
        for item in &plan.sources {
            sources.push(Source {
                name: &item.name,
                service_id: &item.service_id,
                path: &item.path,
                required: item.required,
                access: primary.check_service(cfg, peer, web, &item.service_id)?,
            });
        }
        if primary.outcome == "pass" && crate::aggregate::invalid_request(req, raw_query.is_some())
        {
            primary.stop(
                "deny",
                Some(400),
                "聚合 GET 仅允许空请求体，不接受查询串、升级、范围或条件请求",
            );
        }
    }
    let candidate_service_id = if primary.outcome == "pass" {
        candidate(route, peer)
    } else {
        None
    };
    // A full cutover still checks the primary ACL. Only the trial branch
    // needs to pass an additional service ACL before route policies.
    let mut branches = vec![primary];
    if route.canary_percent > 0 {
        let mut trial = branches[0].clone();
        trial.service_id = &route.canary_service_id;
        trial.percent = route.canary_percent;
        if trial.outcome == "pass" {
            trial.check_service(cfg, peer, web, &route.canary_service_id)?;
        }
        branches.push(trial);
    }
    let rules = route
        .policy_ids
        .iter()
        .map(|id| {
            cfg.policies
                .iter()
                .find(|p| &p.id == id)
                .context("策略不存在")
        })
        .collect::<Result<Vec<_>>>()?;
    for branch in &mut branches {
        if branch.outcome != "pass" {
            continue;
        }
        if web {
            branch.policies(route, &rules, req, peer)?;
            if branch.outcome != "pass" {
                continue;
            }
        }
        match route.action.as_str() {
            "redirect" => match redirect::query(route, raw_query) {
                Ok(_) => branch.stop("redirect", Some(redirect_code(route)), "在网关返回重定向"),
                Err(StatusCode::URI_TOO_LONG) => branch.stop(
                    "deny",
                    Some(414),
                    format!("重定向目标超过 {} 字节", redirect::MAX_LOCATION_BYTES),
                ),
                Err(_) => branch.stop("deny", Some(400), "查询串格式无效，不能生成重定向目标"),
            },
            "static" => branch.online_checks.push("实际文件、目录索引与站点回退"),
            "ai" => branch
                .online_checks
                .push("模型任务、可见部署、服务来源限制、实时额度与响应"),
            "aggregate" => branch
                .online_checks
                .push("实际请求体是否为空、聚合名额、总时限、各源节点健康与 JSON 响应"),
            _ if route.affinity.is_some_and(|a| a.sticky) => branch
                .online_checks
                .push("节点保持、健康状态、连接与上游响应"),
            _ => branch
                .online_checks
                .push("节点调度、健康状态、连接与上游响应"),
        }
    }
    Ok(Decision {
        source,
        branches,
        candidate_service_id,
        sources,
    })
}
