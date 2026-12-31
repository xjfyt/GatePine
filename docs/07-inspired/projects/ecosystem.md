# Higress 插件生态与单机网关的扩展边界

> **对应代码**
> - `src/policy.rs`、`src/web.rs` — 业务策略与 HTTP 请求分派
> - `src/ai.rs`、`src/ai/stats.rs`、`src/llm.rs` — 模型入口、部署准入与用量记录
>
> **维护提示** — 扩展接口、插件安装方式、流式转换或计量口径变化时复核
> **最后验证** — 2027-01-01，核对 GatePine `e21a72c` 源码、Higress v2.2.4 发行说明和各项目在线文档。未运行参考产品

## 一、哪些能力应由网关掌握

[Higress 插件目录](https://higress.cn/plugins)把认证、流量管理、请求转换和模型能力分开。[插件执行机制](https://higress.cn/docs/latest/plugins/wasm-dev/wasm19/)还区分生效范围、阶段和优先级。迁移时，先弄清一次业务请求需要经过哪些检查、由谁提供数据、何时释放资源。插件名相同无法保证结果相同。

GatePine 已有[命名策略和路由引用](./higress.md)、服务并发保护、[模型别名和部署计量](./litellm.md)。下表记录扩展建议。具体可用字段以[配置说明](../../03-config/01-configuration.md)和[模型接入指南](../../03-config/03-ai-gateway.md)为准。

| 场景 | 网关负责 | 适合按需扩展 |
|---|---|---|
| 接入企业账号 | 确定实际路由、可信来源、可转交的字段、等待上限和拒绝结果 | 对接自有身份系统，返回允许、拒绝或服务不可用 |
| 按调用方扣费 | 区分业务请求与上游尝试，提供可信身份、完成状态和已知用量 | 企业价格表、余额预留、结算、对账 |
| AI 长流 | 处理背压、取消、协议结束和资源释放，增量读取用量 | 按业务汇总终态数据，默认不向扩展发送逐帧正文 |
| 动态后端 | 维护服务、健康状态、配置版本和回滚 | 按授权读取容器元数据，生成可审阅的服务变更 |

## 二、让 Rust 扩展可安装、可替换

[Higress 自定义插件](https://higress.cn/docs/latest/plugins/custom/)允许独立分发 Wasm 产物。[v2.2.4 发行说明](https://github.com/higress-group/higress/releases/tag/v2.2.4)记录了插件版本、构建来源和内容摘要之间的联系。GatePine 可以先支持本地安装，记录扩展标识、协议版本、所需权限、产物摘要和部署版本。摘要可用于核对文件一致性，来源可信仍需单独确认。

1. **定义稳定的输入与输出。** [Rust 语言参考](https://doc.rust-lang.org/reference/items/external-blocks.html#abi)没有承诺原生 Rust ABI 稳定。独立编译的插件应使用带版本的消息或字节接口，避免跨动态库传递 Rust 对象。内部插件可以使用同一份业务用例验证结果。
2. **按能力选择执行方式。** 连接外部账号或账本的逻辑适合独立部署，由网关限制并发、消息大小和期限。纯本地规则可以评估 [Rust 的最小 Wasm 目标](https://doc.rust-lang.org/rustc/platform-support/wasm32-unknown-unknown.html)，限制宿主接口、执行指令和线性内存。还要另测编译成本、实例数量和宿主缓冲。默认部署不要求外部运行服务。
3. **按版本发布。** 预览时展示受影响路由、执行顺序和失效依赖。替换插件后，新请求采用新版本，在途请求沿用原有结果。回滚前检查旧产物是否可用。成熟插件转入核心时，复用相同的输入、错误与回归样例，避免新旧逻辑各扣一次。

## 三、从身份到用量的边界

[Higress 外部认证](https://higress.cn/docs/latest/plugins/authentication/ext-auth/)支持选择传递字段和鉴权服务故障行为。[Caddy 2 的前置认证](https://caddyserver.com/docs/caddyfile/directives/forward_auth)可在转发前完成检查，并按配置复制身份头。对 GatePine 建议只提交显式允许的业务字段，保留原始请求体供业务服务读取。客户端传入的同名身份头须先清理。授权超时或返回无效结果时，受保护路由应拒绝转发，并将故障和正常拒绝分开记账。管理登录、管理密钥和供应商凭据均不属于业务认证上下文。

[Higress Token 限流](https://higress.cn/docs/latest/plugins/ai/api-consumer/ai-token-ratelimit/)和[配额管理](https://higress.cn/docs/latest/plugins/ai/api-consumer/ai-quota/)会使用消费者、用量统计和 Redis。GatePine 的本地限额应能独立运行。对接扣费系统时须区分以下结果。

| 发生的事 | 结算与验证建议 |
|---|---|
| 一个业务请求在第一个部署收到 429，第二个部署成功 | 保留两次尝试，业务结算按网关生成的唯一操作标识去重。客户端请求 ID 只用于关联 |
| 上游正常结束，最后一份用量重复出现 | 只取一份有效结果。实际报告的零值与未报告分别表示 |
| 客户端取消、响应超时或未收到用量 | 释放并发，记录未确认的用量。需要核账的预留进入待处理状态 |
| 结算回执丢失或进程重启 | 通过持久账本按同一标识重查、重试和核对结果。仅有内存计数或尽力通知时不能承诺可靠扣款 |

## 四、长流与流量治理的验证方法

[Higress 的流式处理说明](https://higress.cn/docs/latest/plugins/wasm-dev/wasm16/)区分整包缓冲、流式回调与跳过正文。[AI 统计](https://higress.cn/docs/latest/plugins/ai/api-o11y/ai-statistics/)区分首个 Token 和总耗时。v2.2.4 的发行说明还记录了按 HTTP 数据块读取不完整 SSE 事件造成的用量误判。该记录不能解释某台服务器的内存增长原因。

| 问题与依据 | GatePine 应怎样验证 |
|---|---|
| [SSE 事件边界](https://html.spec.whatwg.org/multipage/server-sent-events.html#parsing-an-event-stream)与 HTTP 分块无关 | 拆开 UTF-8 字符和 CRLF，组合多行数据、注释、单独 CR、同块多事件和未完成的尾事件。只按完整事件计量，心跳不计首个有效输出 |
| [Caddy 流式刷新](https://caddyserver.com/docs/caddyfile/directives/reverse_proxy#streaming)将输出时机和缓冲分开处理 | 保持并发相同，分别增加流时长和单事件大小。对照直通、启用观察和协议转换，记录 RSS、活动流、描述符、首输出延迟与排空后的基线。让部分客户端慢读、取消，检查其他请求进度与上游释放 |
| [Traefik v3 在途限制](https://doc.traefik.io/traefik/reference/routing-configuration/http/middlewares/inflightreq/)支持按来源分组 | 按已验证的调用方约束在途数量。一个账号占满个人额度时，另一个有额度的账号仍可使用剩余服务容量。取消后应立即归还名额 |
| [Traefik 重试](https://doc.traefik.io/traefik/reference/routing-configuration/http/middlewares/retry/)区分尝试次数和等待时间 | 第一个节点迟迟无响应时，给后续健康节点保留时间。验证总截止时间、不可重放请求和已经开始发送的流 |
| [Traefik Docker 发现](https://doc.traefik.io/traefik/reference/install-configuration/providers/docker/)可要求显式标记容器 | 默认关闭，按明确授权范围发现。验证容器重建、旧地址仍在线、发现源失联与配置冲突。未启用该功能时网关无须访问容器引擎 |

估算长流内存时，把每条流尚未解析完的事件、待发送数据、协议转换状态和传输缓冲分别计入。按 `e21a72c` 的单事件上限 256 KiB 举例，若 128 条流恰好各留一份接近上限的事件，仅该项就接近 32 MiB。这个算例没有计入额外副本、分配器和套接字，也不能当作实测峰值。固定并发时，缓冲量应受同时在途的数据限制，不能随累计输出字数持续增长。测试中还应先发大事件，随后持续发送小事件，检查大缓冲是否一直占用。

先验证受限扩展、长流释放与单机额度，再评估共享计数、远程插件仓库和跨实例调度。引入可选组件前，分别测量关闭、启用未命中和实际命中的二进制体积、空闲开销、吞吐及尾延迟。关联任务见[下一阶段任务清单](../../09-archive/plans/2026-12-31-next-stage.md)中的 GP-06、GP-09、AI-03 至 AI-06、XR-02、XR-04 和 XR-08。
