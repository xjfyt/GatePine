# Higress 插件生态与单机网关的扩展边界

> **对应代码**
> - `src/policy.rs`、`src/web.rs` — 业务策略与 HTTP 请求分派
> - `plugins/sdk/src/lib.rs`、`src/plugins.rs`、`src/plugins/reports.rs` — 独立 Rust 进程、授权和完成报告
> - `src/plugins/observations.rs`、`src/admin.rs` — 按 ID 记录授权、报告占用和换版时的配置引用
> - `src/ai.rs`、`src/ai/stats.rs`、`src/llm.rs` — 模型入口、部署准入与用量记录
> - `scripts/mcp_readonly.py` — 本机管理指标的只读投影
>
> **维护提示** — 扩展接口、插件安装方式、流式转换或计量口径变化时复核
> **最后验证** — 2027-01-01，保留 GatePine `e21a72c` 的长流算例，按当前源码和接口契约静态复核本机插件，核对 Higress v2.2.4 发行说明与自定义插件文档。未运行参考产品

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

[Higress 自定义插件](https://higress.cn/docs/latest/plugins/custom/)通过独立镜像分发 Wasm 产物，用不同标签切换版本。[v2.2.4 发行说明](https://github.com/higress-group/higress/releases/tag/v2.2.4)记录了插件版本、构建来源和内容摘要之间的联系。GatePine 需要解决的具体问题是切换插件时怎样继续处理旧流的完成报告，同时让普通反代无须启动插件。

1. **协议与安装。** [Rust 语言参考](https://doc.rust-lang.org/reference/items/external-blocks.html#abi)没有承诺原生 Rust ABI 稳定。GatePine 的 [Rust SDK](../../10-developer-api/04-plugins.md)使用独立进程和带版本的本机消息，运维人员安装程序并核对来源。策略只选择受控目录中的插件 ID。未启用插件目录时没有插件队列或工作任务。
2. **切换与回退。** 不同版本使用不同 ID。新请求按新快照选择插件，已获准的旧流在结束时仍向原 ID 报告。按[换版排空约定](../../09-archive/specs/2027-01-01-plugin-drain.md)保留最多 512 个 ID 的观测样本，优先保留仍持有授权或报告名额的项。按需查询当前策略引用和旧样本，常规指标只汇总全进程数据。
3. **验收边界。** 同时运行两个版本，保持旧流并取消其中一条，检查报告归属、重试去重和旧进程回退。区分本机输入拒绝、插件业务拒绝、名额耗尽和通信故障。验证读取状态不会触发授权，换版前取得快照的请求仍可能在换版后进入旧插件。占用为零无法单独证明排空，收到确认也无法证明账款正确。

若将成熟插件转入核心，保留同一组输入、错误和回归样例，避免新旧逻辑对一次请求重复计量。纯本地规则若考虑 [Rust 的最小 Wasm 目标](https://doc.rust-lang.org/rustc/platform-support/wasm32-unknown-unknown.html)，还需单独评估宿主接口、执行预算、线性内存与加载成本。当前本机插件接口不加载 Wasm 镜像。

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

## 五、让维护工具按需读取指标

[MCP 标准输入与输出传输](https://modelcontextprotocol.io/specification/2025-11-25/basic/transports)允许宿主启动本机子进程。[工具规范](https://modelcontextprotocol.io/specification/2025-11-25/server/tools)区分工具结果和协议错误。GatePine 采用[独立只读连接器](../../10-developer-api/08-mcp.md)，仅提供四种固定汇总。用户要追查某个服务或请求时，仍由有相应权限的操作者去管理台查询。

工具无法指定目标、拼接请求或转发正文。每次实际查询都向既有管理端出示专用密钥，撤销后下一次查询失效。汇总过滤只影响工具输出，密钥本身具有完整的指标读取权限，因此只交给受信任的客户端。未使用连接器时不会为此启动进程、暴露端口或增加请求转发工作量。

## 六、排查流量变化

[Grafana 的面板检查器](https://grafana.com/docs/grafana/latest/visualizations/panels-visualizations/panel-inspector/)支持导出 CSV。[Datadog 的时移函数](https://docs.datadoghq.com/dashboards/functions/timeshift/)可以对照不同时间的指标。GatePine 的[小时历史](../../05-maintenance/12-hourly.md)按 UTC 核对相邻两个完整的 24 小时窗口。两边都完整的小时才计入差值，缺失或中断时保留可比的组数。这样重启、缺样不会伪装成流量下降。

CSV 由浏览器按当前时段生成，不增加后台导出任务，也不带访问日志或密钥。归档关闭时不新建历史库。两个窗口至少需要保留 49 小时，包含当前尚未结束的小时。
