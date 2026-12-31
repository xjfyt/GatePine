# 工程进度与验收入口

> **对应代码**
> - `Cargo.toml` — 工程版本和依赖
> - `scripts/smoke.py` — 单机网关回环验证
> - `scripts/protocols.py` — 长连接和双向流验证
> - `scripts/bench.py` — 多站点负载与内存采样
>
> **维护提示** — 更新里程碑、可复现验证入口、测试环境或发布状态时核对
> **最后验证** — 2027-01-01

## 一、首版状态

[工程进度](../../PROGRESS.md)记录实际验证环境、通过项和遗留工作。[下一阶段任务清单](../09-archive/plans/2026-12-31-next-stage.md)汇总已复现问题、优先级和完成条件。[实施计划](../09-archive/plans/2026-12-31-first-release.md)保留首版目标。具体到主机和协议的[单机网关验收](./01-gateway.md)列出最新覆盖范围、故障和重跑方法。Cargo 工程版本与稳定发行状态分别记录。

| 范围 | 实现或检查入口 | 需要核对的结果 |
|---|---|---|
| 配置与发布 | `src/runtime.rs`、`src/history.rs` | 预绑定失败保留旧配置，过期版本产生冲突，恢复后重新读取当前版本 |
| HTTP 与文件 | `src/web.rs`、`src/proxy.rs`、`src/files.rs` | 路径和查询串、资源缺失、前端回退、分段响应、流式刷新 |
| TCP、UDP 与证书 | `src/stream.rs`、`src/tls.rs` | 半关闭、同号端口双协议、多响应、证书握手和透传 |
| 身份与策略 | `src/auth.rs`、`src/policy.rs` | 初始化约束、角色限制、吊销、路由引用和策略组合 |
| 控制台 | `web/src/types.ts`、`web/src/pages/` | 配置表单与 API 一致，试算与实际请求互相印证，错误提示可操作 |
| 前置代理与调用方 | `tests/test_trusted_proxies.py`、`tests/test_consumers.py` | 同一连接跨版本选取来源、轮换凭据、业务配额共享与模型授权 |
| 服务保护 | `tests/test_upstream_limits.py`、`scripts/limiter-protocols.py` | 背压与无进度的差异、流取消释放、WebSocket 升级占用、gRPC 过载拒绝 |
| 小时历史与恢复 | `tests/test_hourly.py`、`scripts/hourly-console-smoke.mjs`、`scripts/recovery.py` | 开关、保留期限、权限、归档和恢复 |
| 策略批量绑定 | `scripts/bindings-console-smoke.mjs` | 作用范围、共享规则、权限、预览冲突和草案 |
| 独立 Rust 插件 | `scripts/plugin-smoke.py`、`scripts/credits-smoke.py`、`deploy/plugins/verify.py` | 认证、用量、预留释放及容器切换 |
| 供应商预设 | `scripts/provider_matrix.py` | 回环请求及流式投影，真实模型另记 |
| 管理台联调 | `scripts/governance-console-smoke.mjs` | 双凭据和预览发布、区分两类 503、按 ID 查找、移动布局 |
| 灰度与访问记录 | `tests/test_route_rollout.py`、`scripts/rollout-console-smoke.mjs` | 精确路由与前缀共存、灰度和切回、实际服务与配置版本、双向头删除 |
| 草案恢复 | `scripts/draft-console-smoke.mjs` | 轮询过期、原用户登录、版本变化导出、换人和降权隔离 |
| 发布与回滚 | `tests/test_operations.py`、`scripts/operation-console-smoke.mjs` | 丢响应后确认版本、重启再查、并发去重、冲突与字数校验 |
| 重试与静态目录 | `tests/test_retry_selection.py`、`tests/test_directory_index.py` | 高权重故障、同服务重试、禁止重放、目录斜杠与相对路径 |
| AI 网关 | `tests/test_ai_gateway.py`、`tests/test_ai_governance.py`、`scripts/ai-console-smoke.mjs` | 本地供应商协议、流式传输、部署切换、凭据和用量、真实浏览器发布 |
| 函数与格式 | `tests/test_responses_format.py`、`tests/test_responses_tools.py`、`scripts/check-responses.py` | 协议投影、显式能力、两轮回传与中断 |
| 本机扩展 | `scripts/plugin-info-smoke.py`、`tests/test_discover_watch.py`、`tests/test_mcp_readonly.py` | 无业务副作用的插件检查、节点同步和密钥撤销 |

## 二、复现验证

使用独立工作目录，先构建前端和调试二进制。以下命令在仓库根目录运行。前端资源检查使用 Node.js 24，网络验证使用 Python 3.9 或更新版本、OpenSSL 和回环临时端口。

```bash
npm --prefix web ci
npm run web:build
node --test web/src/components/*/*.test.mjs
cargo test --locked
cargo build --locked
python3 scripts/smoke.py --require-tls
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B -m unittest discover -s tests
uv run --script scripts/protocols.py --reloads 100
uv run --script scripts/limiter-protocols.py --binary target/debug/gatepine
```

长连接脚本通过 uv 读取脚本内的 Python 依赖。首次安装需要访问依赖源。业务流量留在本地，检查 WebSocket 子协议、双向 gRPC、尾部状态、取消以及换版前后连接的去向。未执行对应脚本的环境须保留“未验证”状态。

使用仓库根目录锁定的 Playwright Core 和匹配的 Chromium 运行浏览器验收。已安装兼容的浏览器时可通过 `CHROMIUM_PATH` 指定可执行文件并跳过安装浏览器步骤。脚本使用临时管理实例、临时身份提供方和独立浏览器上下文。

```bash
npm ci
node_modules/.bin/playwright-core install --only-shell chromium
node scripts/console-smoke.mjs target/debug/gatepine
node scripts/ai-console-smoke.mjs target/debug/gatepine
node scripts/rollout-console-smoke.mjs target/debug/gatepine
node scripts/governance-console-smoke.mjs target/debug/gatepine
node scripts/draft-console-smoke.mjs target/debug/gatepine
node scripts/operation-console-smoke.mjs target/debug/gatepine
node scripts/oidc-smoke.mjs target/debug/gatepine
node scripts/compare-console-smoke.mjs target/debug/gatepine
node scripts/diagnostics-console-smoke.mjs target/debug/gatepine
node scripts/session-console-smoke.mjs target/debug/gatepine
node scripts/merge-console-smoke.mjs target/debug/gatepine
node scripts/audit-console-smoke.mjs target/debug/gatepine
node scripts/bindings-console-smoke.mjs target/debug/gatepine
node scripts/hourly-console-smoke.mjs target/debug/gatepine
node scripts/affinity-console-smoke.mjs target/debug/gatepine
node scripts/request-console-smoke.mjs target/debug/gatepine
node scripts/plugin-console-smoke.mjs target/debug/gatepine
```

## 三、性能与发行边界

发布构建可运行下列短测。脚本在本机创建 100 个站点、1000 条路由与 100 个服务，检查正确性并采样进程常驻内存。具体参数按压测目的调整。更多参数与采样说明见[本地性能回归与长时间观测](../05-maintenance/04-performance.md)。

```bash
cargo build --locked --release
python3 scripts/bench.py --duration 10 --cycles 3 --concurrency 8
```

同机 Python 请求发生器和上游会影响吞吐与尾延迟。与其他代理比较时要固定硬件、资源限额、上游、流量模型和日志策略。正式发布前另行记录两种 Linux 架构的镜像与恢复验证、长连接压力、持续换版和 24 至 72 小时空闲内存变化。
