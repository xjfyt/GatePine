# 日常运维与故障恢复

> **对应代码**
> - `src/main.rs` — 单实例锁、数据目录与进程退出
> - `src/runtime.rs` — 发布准备、资源回收与恢复
> - `src/admin.rs` — 健康状态、版本与监控接口
> - `src/metrics.rs`、`src/metrics/export.rs`、`src/web/grpc.rs` — 统计窗口、会话与 gRPC 终态
> - `tests/test_recovery.py` — 冷备恢复与锁回归
>
> **维护提示** — 路径、运行环境、错误码、发布恢复逻辑及指标口径变化时同步更新
> **最后验证** — 2027-01-01，macOS ARM64 回环核对 JSON 与 Prometheus 文本、会话与调用计数。未连接外部 Prometheus 实例，运行验收见[工程进度](../../PROGRESS.md)

## 一、配置进程

每个实例独占一个本地数据目录。命令行的同名参数优先于环境值。下表说明默认运行方式和需要显式配置的能力。

| 设置 | 默认行为与用途 |
|---|---|
| `GATEPINE_ADMIN` / `--admin` | `127.0.0.1:9080`，仅管理与健康检查，使用 HTTP。远程管理通过受控隧道或单独的 HTTPS 管理入口 |
| `GATEPINE_DATA_DIR` / `--data-dir` | `./data`，包含 `auth.db`、`gateway.db`、`sites/`、`certs/` 和运行锁。不同版本禁止共用活动目录 |
| `GATEPINE_MAX_CONNECTIONS` / `--max-connections` | 业务 TCP 与 UDP 会话的合计上限，默认 8192。按内存、文件描述符和协议调小或调大 |
| `GATEPINE_AI_MAX_INFLIGHT` | 所有 AI 部署共享的在途 POST 上限，1 至 1024，默认 32。调整前评估大请求与流式会话的内存峰值，见[模型接入](../03-config/03-ai-gateway.md) |
| `GATEPINE_POOL_KEYS` | 回源池注册表容量，默认 256，允许 1 至 1024。对照 `upstreamPools.evicted`、回源重连及描述符余量后再调节，重启生效 |
| `GATEPINE_POOL_IDLE` | 显式设置 1 到 256 时固定每池空闲上限。未设置时每池基础值 32，明文 HTTP/1.1 每池最多再借 32，全实例共享 256 条余量，见[性能回归](./04-performance.md) |
| `GATEPINE_METRICS_HISTORY_HOURS` | 默认 0 关闭。1 至 744 启用独立的[小时合计](./12-hourly.md)，仅保存全实例统计，重启生效 |
| `GATEPINE_BOOTSTRAP_TOKEN` | 默认不设，只能本地直接初始化。容器首次启动需临时高强度令牌。完成初始化后移除并重启 |
| `GATEPINE_UPSTREAM_CA` | 启动时读取的附加 PEM 信任根文件，用于内网 HTTPS 回源。默认 WebPKI 根 |
| `GATEPINE_KEY_*` | 为单密钥策略和业务调用方提供密钥。配置只引用变量名，变量值需通过运行环境注入。新增或更改变量后重启实例 |
| `TOKIO_WORKER_THREADS` | 业务连接工作线程数，默认按系统可用并行度选择且最多 8 个，显式允许 1 到 128。每线程有独立的 I/O 事件循环。按 CPU 配额与回源连接数调节，另保留一个管理和监听线程 |
| `RUST_LOG` | 默认 `gatepine=info`，通过标准输出观察启动、恢复与配置版本事件 |

管理员可设置[单点登录](../03-config/02-single-sign-on.md)，账号与密钥分开管理。会话有效期 12 小时，账号最多 16 条会话。[访问密钥](../10-developer-api/02-access-keys.md)有效期 1 至 90 天，在创建时保存一次显示的凭据。配置访问者可以查看业务资源和内部端点，只授权给可信管理人员。operator 可更改整个实例的转发目标与策略，未实现多项目隔离。不要在业务路由中直接转发到管理端。

## 二、定位问题

将控制台、套接字和业务请求分开核实。通过 `curl -i http://127.0.0.1:9080/healthz` 查看就绪状态。200 表示当前实例已成功加载配置，空配置也可就绪。单个上游是否可达还需要实际请求。

| 现象 | 先检查 | 处理 |
|---|---|---|
| 管理端启动失败 | 地址占用、数据目录锁、权限和日志 | 停掉同目录旧进程或指定不同目录。不要删除活动进程使用的锁文件 |
| 管理可用，健康状态 503 | 最近持久化版本的端口、证书、静态挂载恢复失败 | 此时业务入口全部暂缓。恢复依赖后重新发布，或恢复可用历史版本。复查 200 与实际请求 |
| 发布或回滚丢失响应 | 操作标识、原操作者、已提交版本和当前版本 | 在控制台重新核对，或用原身份查询 `GET /admin/v1/operations/{operationId}`。未知状态无法证明提交失败，核实前保留草案 |
| 预检通过但发布冲突 | 基线是否过期、预绑定后端口是否被其他应用占用 | 重新载入版本、比对草案并重新预检。不要盲目重发旧配置 |
| 404 或回源路径错误 | 域名、监听器、方法、完整路径段、去前缀和 SPA 规则 | 用路由试算对照实际 Host 和上游收到的路径。区分静态未找到与上游 404 |
| 新增负载均衡器后出现 400 或 431 | 日志 `invalid_source`，检查可信对端是否写入有效地址，是否超过 16 跳或 1024 字节 | 核对代理的覆盖、追加行为和监听范围，再回退到已验证的来源配置 |
| 调用方收到 429 | 对比 `consumers` 和 `ai.targets` 的当前窗口，排查策略的每秒速率 | 先确定耗尽的是调用方、路由共享策略还是模型部署额度。重发相同请求仍可能消耗调用方额度 |
| 返回 503 但上游没有请求 | `service_busy` 或 `no_healthy` | 查 `serviceLimits` 中的在途数、拒绝数和健康状态，排除未结束的长流。只有 `upstream` 且状态 503 表示普通代理确实收到了上游 503 |
| 客户端只收到部分响应 | `idle_timeout`、`cancelled` 或 `stream_error` | 检查上游心跳间隔、客户端是否取消、`idleTimeouts` 和首个错误发生的配置版本。发送响应头后无法再重写状态 |
| gRPC 返回 HTTP 200 仍有错误 | 同一条日志的 `grpcStatus` 和 `reason` | `"14"` 表示 UNAVAILABLE。`missing` 或 `invalid` 时先检查是否及时给出唯一有效的尾部状态 |
| 没有已结束请求但有流量 | `sessions[].active`、`llm.activeStreams`、服务在途与分钟字节 | TCP、SSE、gRPC 等可跨分钟持续传输。先查是否存在在途流，再对照结束后的服务累计量 |
| HTTP 延迟平稳但原有 P95 告警 | `http.p95Ms` 与 `sessions[].p95Ms` 的样本数和各自耗时 | 确认原告警是否汇总了长连接事件。执行下文的采集迁移步骤 |
| 502 / 503 / 504 | 建连失败、TLS 校验、健康状态、超时、文件描述符和短连接速率 | 核对上游、SNI、CA、超时和池复用。对齐服务端 keep-alive 时限，并用固定并发复测 |
| 容器内部可用但宿主不可达 | 监听 IP、TCP/UDP 协议及宿主映射 | 修改 Compose 映射后重建容器，参见[部署说明](../06-build/01-docker.md) |

需要串联上下游时，先在路由开启 `requestId`。复现一次请求，用响应的 `X-Request-ID` 在概览检索并核对上游日志。最近记录只在内存中保留，繁忙站点应及时查看。服务保护、连接池、节点和插件统计还可使用[有界 Prometheus 导出](./13-prometheus.md)。调用方明细通过管理端 JSON 接口读取。请求 ID 不进入采集标签。

原生 gRPC 服务过载时，调用端收到 `UNAVAILABLE`，网关日志用 503 和 `service_busy` 记录本地原因。确认并发余量后再由客户端根据调用语义决定是否重试。

排查灰度时按配置版本、路由和实际服务筛选近期日志。先确认该版本已发布，再看有回源地址的记录。主服务通过且灰度服务拒绝的请求会记到灰度服务，状态为 403。若需停止灰度，把两个灰度字段一起移除后发布，或恢复历史版本。既有长流继续执行原配置，不会因切回而迁移。

访问日志与分钟指标在内存中有界保留。重启会清空运行时计数。要跨重启留存，可用仅授予 `metrics:read` 的密钥采集 `/admin/v1/metrics/prometheus`。访问日志不存正文和原始 URL，持久化的配置与身份审计独立保存。WebSocket 升级握手只记一次 HTTP 请求，隧道持续期间全局流量随传输增加，隧道关闭后将字节补入原路由、服务和接口。

### 1、升级监控采集

用已有会话或只读采集密钥，从同一管理入口读取 `/admin/v1/metrics` 与 `/admin/v1/metrics/prometheus`。前者含访问记录，采集和诊断环节均应限制访问。切换前留存原告警规则，先让新查询与旧查询并行观察一个有业务流量的完整窗口。

1. 监控 HTTP 服务时，使用 `http.samples` 判断有无样本，再读 `http.p95Ms` 等耗时。分钟趋势使用 `series[].httpSamples` 和 `httpP95Ms`。旧实例缺少这些字段时保留原有全部事件曲线，分别标明口径。
2. 对 SSH 和数据库透传，核对对应服务的流量和 TCP 会话。对 WebSocket，分别检查 101 握手、升级后的活跃数、结束后的会话时长。UDP 丢弃记录不能用来计算会话时长。
3. 对 gRPC，按 `grpc.errors` 与 `grpc.requests` 计算调用错误率，按 `grpc.statuses` 查原因，避免把 2xx 全部归为成功。按进程累计值求区间增量时，跨重启的样本另起基线。每个调用只计一次错误，不将应用错误与全局错误相加。
4. 回退到旧程序前恢复原告警，确认采集目标与时间标签。新字段缺席表示版本不支持，保留缺值，避免补成零延时或零错误。

下面的 [PromQL 分位数查询](https://prometheus.io/docs/prometheus/latest/querying/functions/#histogram_quantile)按采集任务和实例计算最近五分钟的 HTTP P95，单位毫秒。请将 `job` 的示例值替换为实际采集任务名。窗口内需要足够的采集点和已结束请求，空窗口应保留缺值。

```promql
1000 * histogram_quantile(
  0.95,
  sum by (job, instance, le) (
    rate(gatepine_http_request_duration_seconds_bucket{job="gatepine"}[5m])
  )
)
```

要查询每种会话的 P95，将指标替换为 `gatepine_session_duration_seconds_bucket`，同时在 `by` 中保留 `protocol`。不要直接平均多个实例的 P95。控制台显示的进程累计分位值与上面的滑动时间窗、估算方法不同。详见[指标字段和直方图边界](../10-developer-api/01-management-api.md)。

### 2、在隔离环境复核

准备 Rust、Python 3、OpenSSL 与 uv，在仓库根目录运行。协议脚本首次运行需要获取锁定的测试依赖。全部操作使用临时数据目录与回环地址，不加载当前实例的管理凭据或业务配置。

```bash
cargo build --locked
cargo test --locked metrics::
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" GATEPINE_TEST_LIVE_MINUTES=1 \
  python3 -B -m unittest discover -s tests -p 'test_*_metrics.py' -v
uv run --script scripts/protocols.py --binary target/debug/gatepine --reloads 3
```

`GATEPINE_TEST_LIVE_MINUTES=1` 启用约两分钟的真实传输，省略时跳过此项。检查跨分钟流量没有在结束时重复增加，同一请求的 HTTP 握手与隧道各自计时。协议脚本还会在换版中保持既有连接，检查新的流使用当前目标、RPC 尾部状态可读、取消可传至上游。自建采集对照时先让流量稳定，再对比直方图 `_count` 与对应 JSON 样本数，避免两次读取之间的新请求影响结果。

## 三、备份、升级和还原

备份需要同时保留数据库、站点目录、证书与私钥。身份库包含口令摘要和有效凭据的校验信息。将备份放在限制访问的加密存储中，环境注入的信任根与密钥另行备份。导出控制台配置 JSON 不能代替整机备份。

1. 暂停新流量，等待业务排空，停止实例并确认进程已退出。容器使用 `docker compose stop`，不要移除卷。
2. 完整复制数据目录，包括可能存在的 SQLite 辅助文件和站点。挂载的外部站点内容须单独保存。路径与权限保持一致，避免覆盖任何活动实例。
3. 将备份还原到新的空目录。先用原二进制、隔离的网络和测试入口确认恢复。指定新的管理端口不会改变库中已保存的业务监听地址。确认原端口可用或在隔离环境演练。
4. 核对 `/healthz`、管理员登录、证书、站点内容、转发及发布历史。确认恢复后再在副本上验证新二进制。失败时切回原程序与原目录。
5. 日常配置回滚从历史内容产生新的递增版本，历史中只保留最近 100 次发布。回滚不会还原文件或外部系统，保留被引用的旧证书和挂载，直到相关版本全部过期。

以下命令使用临时数据目录进行恢复演练，不读取现有网关配置。

```sh
cargo build --locked
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B tests/test_recovery.py -v
```
