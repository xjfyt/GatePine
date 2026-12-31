# Higress 路由与策略

> **维护提示** — 调整策略复用、限额或执行顺序时复核
> **最后验证** — 2026-12-31

## 一、参考行为

[Higress 最新版插件说明](https://higress.cn/docs/latest/user/plugins/intro/)介绍全局、域名和路由三个作用范围。策略复用可以减少重复配置。多级覆盖也增加了判断实际生效范围的成本。

## 二、实现与差异

2026-12-31 核对 `src/model.rs` 与 `src/policy.rs`。GatePine 在配置中定义命名策略，HTTP 路由使用 `policyIds` 显式引用。限流计数按策略标识汇总。两条路由使用同一限流策略时共享额度。若要分别计数，应使用两个不同的策略标识。

迁移时逐条展开域名和全局策略，确认每条路由应该引用哪些规则。不能直接加载现有 Wasm 插件，也不能凭同名策略推定相同的覆盖行为。

## 三、按来源限制访问

[Higress IP 访问限制](https://higress.cn/docs/latest/user/plugins/security/ip-restriction/)可针对服务或路由配置 IP 和网段。GatePine 将服务级限制放在服务上，HTTP 路由还可挂载独立策略。两层都通过才允许转发，单层内部优先拒绝黑名单。四层使用实际连接来源，HTTP 默认同样处理。启用[可信代理](./caddy.md)后，业务策略、服务访问控制及模型筛选共享一次解析结果。

## 四、灰度、头处理与模型额度

本次核对 [Higress 高阶流量治理](https://higress.cn/docs/latest/user/annotation-use-case/)中的精确路径、按权重分流和头处理。GatePine 把精确匹配和第二个服务的权重直接放在 HTTP 代理路由上，复用已有服务和策略。试算解释候选目标，真实访问记录所选版本和服务，避免把单次试算当作流量分布。主服务来源限制始终生效，灰度服务可以进一步收紧范围。重复头的删除与设置顺序见[流量处理](../../04-modules/01-data-plane.md)。

[Higress 的 Token 限流](https://higress.cn/docs/latest/plugins/ai/api-consumer/ai-token-ratelimit/)与[LiteLLM 的多维限流](https://docs.litellm.ai/docs/proxy/rate_limits)用于梳理计量对象。GatePine 首先支持单实例、单部署的已报告 Token 窗口，并将配额不足和供应商冷却分开呈现。多个调用方共享同一个部署额度。业务调用方的身份、公开模型授权及每分钟请求数归入命名策略。一次调用可产生多次部署尝试。上游还没收到请求就耗尽服务并发时，记录服务拒绝并保留调用方计量，退还未用的部署名额。跨实例合计仍待设计。

后续核对项和验收方法见[单机网关能力差距与验收顺序](../../09-archive/plans/2026-12-31-higress-gap-review.md)。
