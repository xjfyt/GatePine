//! Compare a bounded set of synthetic requests without cloning either config
//! per sample. Include changes hidden by redaction (e.g. redirect queries).
use super::{Sample, explain, sample, unmatched, validate_candidate};
use crate::model::{Config, Listener};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};

const MAX_SAMPLES: usize = 32;
const MAX_SAMPLE_BYTES: usize = 32 * 1024;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Batch {
    base_revision: u64,
    config: Config,
    samples: Vec<Value>,
}

// Only referenced candidate resources need checking. Removing one requires
// changing or removing its parent, which is reported independently.
fn modified<'a, T: Clone + Eq>(
    before: &[T],
    after: &'a [T],
    id: impl Fn(&T) -> &str,
    align_notes: impl Fn(&mut T, &T),
) -> HashSet<&'a str> {
    let old: HashMap<_, _> = before.iter().map(|item| (id(item), item)).collect();
    let mut changed = HashSet::new();
    for item in after {
        if let Some(&prev) = old.get(id(item)) {
            if prev == item {
                continue;
            }
            let mut copy = prev.clone();
            align_notes(&mut copy, item);
            if &copy == item {
                continue;
            }
        }
        changed.insert(id(item));
    }
    changed
}

struct Changes<'a> {
    routes: HashSet<&'a str>,
    services: HashSet<&'a str>,
    policies: HashSet<&'a str>,
    certs: HashSet<&'a str>,
}

impl<'a> Changes<'a> {
    fn new(old: &Config, new: &'a Config) -> Self {
        Self {
            routes: modified(
                &old.routes,
                &new.routes,
                |r| &r.id,
                |a, b| a.note.clone_from(&b.note),
            ),
            services: modified(
                &old.services,
                &new.services,
                |s| &s.id,
                |a, b| a.note.clone_from(&b.note),
            ),
            policies: modified(
                &old.policies,
                &new.policies,
                |p| &p.id,
                |a, b| {
                    a.note.clone_from(&b.note);
                    for (old, new) in a.consumers.iter_mut().zip(&b.consumers) {
                        old.note.clone_from(&new.note);
                    }
                },
            ),
            certs: modified(&old.certificates, &new.certificates, |c| &c.id, |_, _| {}),
        }
    }

    fn describe(
        &self,
        current: &Config,
        next: &Config,
        listeners: (Option<&Listener>, Option<&Listener>),
        before: &Value,
        after: &Value,
    ) -> Vec<String> {
        let mut reasons = Vec::new();
        if listeners.0 != listeners.1 {
            reasons.push("监听器配置有变化".into());
        }
        if listeners.1.is_some_and(|l| {
            l.certificate_ids
                .iter()
                .any(|c| self.certs.contains(c.as_str()))
        }) {
            reasons.push("绑定的证书配置有变化".into());
        }
        if before != after {
            reasons.push("匹配、来源或分支结果有变化".into());
        }
        let id = after["routeId"].as_str().unwrap_or_default();
        let Some(route) = next.routes.iter().find(|r| r.id == id) else {
            return reasons;
        };
        if self.routes.contains(id) {
            reasons.push("命中路由的配置有变化".into());
        }
        if route
            .policy_ids
            .iter()
            .any(|p| self.policies.contains(p.as_str()))
        {
            reasons.push("绑定的策略有变化".into());
        }
        if let Some(plan) = &route.aggregate {
            // A source can keep the same verdict for this sample even though
            // a path grant, ACL, node or limit changed. Never echo those values.
            for source in &plan.sources {
                let service = source.service_id.as_str();
                if !self.services.contains(service) {
                    continue;
                }
                let mut reason = format!("聚合源 {} 引用的服务 {service} 配置有变化", source.name);
                let old = current.services.iter().find(|s| s.id == service);
                let new = next.services.iter().find(|s| s.id == service);
                if let Some((old, new)) = old.zip(new) {
                    if old.aggregate_paths != new.aggregate_paths {
                        reason.push_str("，聚合路径许可已调整");
                    }
                    if old.allow_ips != new.allow_ips || old.deny_ips != new.deny_ips {
                        reason.push_str("，来源限制已调整");
                    }
                }
                reasons.push(reason);
            }
        }
        let mut service_change = self.services.contains(route.service_id.as_str())
            || self.services.contains(route.canary_service_id.as_str());
        if route.action == "ai" {
            let old = current.ai_targets.iter().filter(|t| t.route_id == id);
            let new = next.ai_targets.iter().filter(|t| t.route_id == id);
            service_change |= new
                .clone()
                .any(|t| self.services.contains(t.service_id.as_str()));
            if !old.eq(new) {
                reasons.push("关联的模型部署有变化".into());
            }
        }
        if service_change {
            reasons.push("关联的服务配置有变化".into());
        }
        reasons
    }
}

fn evaluate(config: &Config, listener: Option<&Listener>, req: &Sample) -> Result<Value> {
    match listener {
        Some(l) => explain(config, l, req),
        None => Ok(unmatched(vec!["此版本没有指定的监听器".into()], false)),
    }
}

pub fn compare(input: Value, revision: u64, current: &Config) -> Result<Value> {
    ensure!(
        input
            .get("samples")
            .and_then(Value::as_array)
            .is_some_and(|samples| (1..=MAX_SAMPLES).contains(&samples.len())),
        "每次对照需提供 1 至 {MAX_SAMPLES} 个样例"
    );
    let batch: Batch = serde_json::from_value(input)
        .map_err(|_| anyhow::anyhow!("请检查对照字段、基线版本和候选配置"))?;
    if batch.base_revision != revision {
        return Err(crate::history::Conflict {
            base: batch.base_revision,
            current: revision,
        }
        .into());
    }
    let next = &batch.config;
    validate_candidate(next)?;
    let changes = Changes::new(current, next);
    let mut results = Vec::with_capacity(batch.samples.len());
    // Stop encoding at the cap even for a malformed multi-megabyte sample.
    let mut scratch = vec![0u8; MAX_SAMPLE_BYTES];
    for (i, raw) in batch.samples.into_iter().enumerate() {
        let number = i + 1;
        ensure!(
            serde_json::to_writer(scratch.as_mut_slice(), &raw).is_ok(),
            "第 {number} 个样例超过 {MAX_SAMPLE_BYTES} 字节"
        );
        let req = sample(raw).with_context(|| format!("第 {number} 个样例"))?;
        let l = current.listeners.iter().find(|l| l.id == req.listener_id);
        let r = next.listeners.iter().find(|l| l.id == req.listener_id);
        ensure!(
            l.is_some() || r.is_some(),
            "第 {number} 个样例的监听器在两个版本中都不存在"
        );
        let before = evaluate(current, l, &req)
            .with_context(|| format!("第 {number} 个样例在生效版本中无效"))?;
        let after = evaluate(next, r, &req)
            .with_context(|| format!("第 {number} 个样例在候选版本中无效"))?;
        let reasons = changes.describe(current, next, (l, r), &before, &after);
        let mut pair = json!({"changed": !reasons.is_empty(), "changes": reasons});
        pair["before"] = before;
        pair["after"] = after;
        results.push(pair);
    }
    let mut result = json!({"baseRevision":revision});
    result["results"] = Value::Array(results);
    Ok(result)
}
