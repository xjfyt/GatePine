# 使用 Prometheus 排查服务拒绝和节点下线

> **对应代码**
> - `src/admin.rs`、`src/metrics/export.rs`、`src/metrics/export/runtime.rs` — 权限入口、文本格式和快照预算
> - `src/pool.rs`、`src/pool/limits.rs`、`src/proxy/client.rs`、`src/plugins.rs` — 节点、服务保护、回源池和插件的统计来源
> - `tests/test_prometheus_snapshot.py` — 隔离进程比对、配置换版与容量边界
>
> **维护提示** — 调整管理授权、统计口径、指标名、配置换版、标签或导出预算时核对
> **最后验证** — 2027-01-01，macOS ARM64 隔离进程回环比对 JSON 与文本，覆盖空配置、权限、SSE 跨版本排空、正文超时、节点故障、插件不可用、容量边界与标签过滤。未连接外部 Prometheus 实例

## 一、接入与核对

服务出现 503 时，先区分网关入口饱和、服务拒绝、节点不可选与插件失败。控制台和 [JSON 接口](../10-developer-api/01-management-api.md)可直接查看详情。需要保留趋势时，再让现有采集器访问管理端口，网关无需安装额外组件。

- 采集地址为 `GET /admin/v1/metrics/prometheus`，响应为 [Prometheus 文本格式 0.0.4](https://prometheus.io/docs/instrumenting/exposition_formats/)，媒体类型为 `text/plain; version=0.0.4; charset=utf-8`。使用管理员会话或仅授予 `metrics:read` 的 [viewer 访问密钥](../10-developer-api/02-access-keys.md)。未认证返回 401，权限不足返回 403。该权限也允许查看 JSON 的近期访问记录。请限制管理入口网络访问。
- 沿用已有请求、字节、路由、会话、gRPC 和直方图。采集迁移与 HTTP 分位数见[日常运维](./01-operations.md)。下表只列运行快照新增的指标，名称均省略前缀 `gatepine_`。
- 采集时读取当前配置与已有统计，不发起健康探测、访问插件或查询上游，不为业务请求附加计数器。同一进程同时最多生成两份采集快照，其他采集请求等待。各计数独立采样，换版或流量变化期间两次读取可以不同。先比对 `config_revision` 与 JSON 的 `revision`，再在流量稳定时比对数值。

## 二、判读入口和回源池

没有标签的指标按网关实例读取。下表中以 `_total` 结尾的均为 counter，表示本进程累计次数，重启后清零。其他均为 gauge，表示采样时刻的状态、数量或上限。布尔值用 1 表示是，0 表示否。

| 指标 | JSON 字段与含义 |
|---|---|
| `ready`、`config_revision` | `ready`、`revision`。实例是否已成功加载配置及当前版本，空配置也可就绪 |
| `connections_active`、`connections_limit` | `connections.active`、`limit`。业务入口的 TCP 连接与 UDP 会话名额占用及总额。HTTP/2 一条连接可承载多个请求 |
| `upstream_pool_capacity`、`upstream_pool_registered`、`upstream_pool_reactors` | `upstreamPools.capacity`、`registered`、`reactors`。池键容量、已登记键数及涉及的事件循环数。不能从中推算打开的套接字数 |
| `upstream_pool_created_total`、`upstream_pool_evicted_total` | `created`、`evicted`。池键创建与淘汰次数，持续同时增长时核对回源目标数量 |
| `upstream_pool_idle_limit`、`upstream_pool_reserve_capacity`、`upstream_pool_reserve_in_use` | `idleLimit`、`reserveCapacity`、`reserveInUse`。每池基础空闲上限、实例额外空闲名额及其占用。固定每池上限时后两项为 0 |

## 三、按服务和节点排查

服务保护系列只有 `service` 标签，取配置中的服务 ID。节点系列另有 `node` 标签，取当前服务 `endpoints` 数组中从 0 开始的下标。对照当前版本的 JSON `health` 行序可定位具体节点。地址变更、删除或重排后同一下标可能对应另一台机器，请按版本分段查看。

| 指标 | 类型 | JSON 字段与判断依据 |
|---|---|---|
| `service_max_in_flight`、`service_in_flight` | gauge | `serviceLimits[].maxInFlight`、`inFlight`，共享并发上限及占用。上限为 0 表示不限并发。长流在结束或取消前持续占用 |
| `service_response_idle_seconds` | gauge | `responseIdleMs` 除以 1000，单位秒，允许小数，0 表示关闭响应正文空闲保护 |
| `service_rejected_total`、`service_idle_timeouts_total` | counter | `rejected`、`idleTimeouts`，累计拒绝和响应正文空闲超时。超时发生在响应头发送以后时客户端可能仍看到 200 |
| `node_healthy`、`node_drain`、`node_in_flight` | gauge | `health[].healthy`、`drain`、`inFlight`，调度器健康标记、是否停止接收新流量及剩余占用。在途包括连接尝试、请求和已有会话，不计空闲连接和主动探测。初始健康标记不能证明已成功回源。健康且正在排空的节点仍可有旧请求 |

相同服务 ID 调整阈值和地址后继续累计。两项保护均关闭时省略该服务的保护系列，节点系列仍可用。移除服务后两组系列消失，重新加入或重启后服务计数重新开始。节点切到排空后，先确认 `node_in_flight` 为 0，再移除节点。

## 四、检查插件授权和报告

`plugin_enabled` 为 0 时未启用插件目录，其余插件指标均省略。启用时，指标与 JSON `plugins` 对应，按当前进程所有插件合计，不按插件或请求分组。

| 指标 | 类型 | JSON 字段 |
|---|---|---|
| `plugin_concurrency_limit`、`plugin_in_flight` | gauge | `concurrencyLimit`、`inFlight`，授权并发上限和占用 |
| `plugin_allowed_total`、`plugin_denied_total`、`plugin_busy_total`、`plugin_unavailable_total` | counter | `allowed`、`denied`、`busy`、`unavailable`，授权允许、拒绝、名额不足和不可用次数 |
| `plugin_report_capacity`、`plugin_report_pending` | gauge | `reportCapacity`、`reportPending`，完成报告容量和未释放名额，包含长流已预留、排队和投递中的报告 |
| `plugin_report_acknowledged_total`、`plugin_report_failed_total`、`plugin_report_retries_total` | counter | `reportAcknowledged`、`reportFailed`、`reportRetries`，确认、最终失败及重试次数 |

## 五、确认采集范围

JSON 保留运维定位细节。文本导出按[现有管理 API 的采集约定](../10-developer-api/01-management-api.md)固定指标名，服务和节点标签只使用逻辑 ID 与节点序号。请给路由和服务取不含用户、密钥、域名或地址的逻辑名。采集器不会使用账户、凭据、原始路径、请求 ID、URL、备注或回源地址字段作标签。版本号仅作为样本值。

| 范围 | 每次采集上限 | 省略提示，均为 gauge |
|---|---|---|
| 服务保护 | 按配置顺序取前 256 个启用保护的服务，每个 5 条系列 | `service_limits_omitted` 为本次未展示的保护行数 |
| 节点 | 按服务和节点配置顺序全局取前 1024 个，每个 3 条系列 | `nodes_omitted` 为本次未展示的节点数 |
| 路由 | 进程保留最多 1024 个普通路由 ID，另有内置汇总行。超出预算的新 ID 合并到 `<other>` | `routes_omitted` 仅统计采集时因 ID 为 IP 字面量而省略的路由行 |

IP 字面量形式的服务或路由 ID 也会被省略并计入相应提示。没有相关配置时省略数为 0，明细没有样本。服务和节点预算互相独立，累计最多 4352 条明细系列，限制仅针对单次采集。频繁更名会在外部时序库中增加历史系列。出现省略时，请从同版本的 JSON 核对完整列表，避免把缺值当成 0。

下例在 Prometheus 查询最近五分钟出现并发拒绝的服务。窗口内需有足够的采集样本。采集器自身的 `up`、`gatepine_ready` 与两项省略提示应一并检查。

```promql
increase(gatepine_service_rejected_total[5m]) > 0
```

排空期间，可用下式列出仍有连接或请求的维护中节点。结果为空时，先核对配置版本和 `gatepine_nodes_omitted`，再从管理端确认该节点仍存在。

```promql
(gatepine_node_in_flight > 0) and (gatepine_node_drain == 1)
```

需要回归文本契约时，在仓库根目录构建当前版本并运行隔离回环测试。测试只使用独立数据目录和本机临时端口。

```bash
cargo build --locked
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -m unittest discover -s tests -p test_prometheus_snapshot.py
```

在 macOS 或 Linux 上应运行 6 个用例。若结果含 `skipped`，先核实二进制路径和 Unix 套接字支持。测试对齐 256 个受保护服务和 1024 个节点的边界，再增加 1 个受保护服务和 2 个节点，预期两项省略数分别为 1 和 2。随后仅关闭首个服务的保护，两项省略数变为 0 和 2。
