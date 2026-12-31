//! AI routes are protected collections of deployments, never open relays.
use crate::{
    model::{AiTarget, Config, Service},
    routing::normalize_path,
};
use anyhow::{Context, Result, ensure};
use http::uri::PathAndQuery;
use std::{
    collections::{HashMap, HashSet},
    net::IpAddr,
};

pub(crate) fn name(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value.split('/').all(|s| !matches!(s, "" | "."))
        && !value.contains("..")
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.' | b':' | b'/'))
}

fn key_ref(key: &str) -> bool {
    key.len() <= 128
        && key.strip_prefix("GATEPINE_AI_").is_some_and(|tail| {
            !tail.is_empty()
                && tail
                    .bytes()
                    .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        })
}

fn service_for(target: &AiTarget, svc: &Service) -> Result<()> {
    let id = &target.id;
    ensure!(
        matches!(svc.protocol.as_str(), "https" | "http")
            && !svc.preserve_host
            && svc.host_header.is_none()
            && svc.server_name.is_empty()
            && !svc.endpoints.is_empty(),
        "AI 目标 {id} 需要 HTTP(S) 服务，不能启用 preserveHost、设置 hostHeader 或重写服务名"
    );
    let local = svc.endpoints.iter().all(|ep| {
        ep.host
            .parse::<IpAddr>()
            .is_ok_and(|ip| ip.to_canonical().is_loopback())
    });
    ensure!(
        local || svc.protocol == "https",
        "AI 目标 {id} 非回环地址必须使用 HTTPS"
    );
    if target.key_env.is_empty() {
        ensure!(local, "AI 目标 {id} 非回环地址必须设置供应商密钥引用");
    } else {
        ensure!(
            key_ref(&target.key_env),
            "AI 目标 {id} 的密钥引用须以 GATEPINE_AI_ 开头，仅含大写字母、数字或下划线且最多 128 字节"
        );
        ensure!(
            svc.endpoints.len() == 1,
            "AI 目标 {id} 的供应商密钥只能绑定单一节点"
        );
    }
    Ok(())
}

pub fn validate(cfg: &Config) -> Result<()> {
    ensure!(cfg.ai_targets.len() <= 512, "最多允许 512 个 AI 目标");
    let mut routes: HashMap<_, bool> = cfg
        .routes
        .iter()
        .filter(|r| r.action == "ai")
        .map(|r| (r.id.as_str(), false))
        .collect();
    if routes.is_empty() && cfg.ai_targets.is_empty() {
        return Ok(());
    }
    let services: HashMap<_, _> = cfg.services.iter().map(|s| (s.id.as_str(), s)).collect();
    let mut seen = HashSet::new();
    for t in &cfg.ai_targets {
        let id = &t.id;
        ensure!(
            (1..=64).contains(&id.len())
                && !matches!(id.as_str(), "." | "..")
                && id
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'.')),
            "AI 目标标识符需要 1 至 64 个字母、数字、点、下划线或连字符，不能为 . 或 .."
        );
        ensure!(seen.insert(id), "AI 目标 {id} 重复");
        *routes
            .get_mut(t.route_id.as_str())
            .with_context(|| format!("AI 目标 {id} 必须绑定有效的 AI 路由"))? = true;
        ensure!(
            matches!(t.provider.as_str(), "openai" | "anthropic" | "gemini"),
            "AI 目标 {id} 协议不受支持"
        );
        ensure!(
            matches!(t.task.as_str(), "" | "chat")
                || (matches!(t.task.as_str(), "embeddings" | "responses")
                    && t.provider == "openai"),
            "AI 目标 {id} 的任务无效，embeddings 和 responses 仅支持 openai 协议"
        );
        super::capabilities::validate(t)?;
        ensure!(
            t.tpm <= 1_000_000_000,
            "AI 目标 {id} 每分钟 Token 数不能超过十亿"
        );
        ensure!(
            name(&t.alias)
                && name(&t.model)
                && !(t.provider == "gemini" && t.model.contains(['/', ':'])),
            "AI 目标 {id} 的模型名或别名无效，长度应为 1 至 128 字节，Gemini 模型名不能含 / 或 :"
        );
        ensure!(
            t.priority <= 1000
                && t.weight <= 1000
                && t.max_concurrency <= 1024
                && t.rpm <= 1_000_000,
            "AI 目标 {id} 优先级、权重、并发或每分钟请求数超出上限"
        );
        let base = &t.base_path;
        ensure!(
            base.is_empty()
                || base == "/"
                || (!base.ends_with('/')
                    && base.len() <= 1024
                    && normalize_path(base).is_ok_and(|p| p == *base)
                    && base.parse::<PathAndQuery>().is_ok()),
            "AI 目标 {id} 的基础路径须为规范绝对路径，除根路径外不能以 / 结尾"
        );
        service_for(
            t,
            services
                .get(t.service_id.as_str())
                .with_context(|| format!("AI 目标 {id} 引用的服务不存在"))?,
        )?;
    }
    let protected: HashSet<_> = cfg
        .policies
        .iter()
        .filter(|p| !p.api_key_env.is_empty() || !p.consumers.is_empty())
        .map(|p| p.id.as_str())
        .collect();
    for r in cfg.routes.iter().filter(|r| r.action == "ai") {
        ensure!(
            routes.get(r.id.as_str()).copied().unwrap_or(false),
            "AI 路由 {} 至少需要一个目标",
            r.id
        );
        ensure!(r.query.is_empty(), "AI 路由 {} 不支持查询参数匹配", r.id);
        ensure!(
            r.policy_ids.iter().any(|p| protected.contains(p.as_str())),
            "AI 路由 {} 须绑定包含客户端 API 密钥或调用方的策略",
            r.id
        );
    }
    Ok(())
}
