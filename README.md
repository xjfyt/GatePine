# GatePine

> **对应代码**
> - `src/main.rs` — 启动、管理监听与数据目录
> - `web/src/App.vue` — 中文控制台
> - `compose.yaml` — 单机部署入口
>
> **维护提示** — 部署入口、依赖、支持范围和验证状态变化时同步更新
> **最后验证** — 2027-01-01

## 一、能用它做什么

GatePine 是面向自托管网站、API 和内网端口的 Rust 网关。一个进程内运行代理、中文控制台和管理 API，本地 SQLite 保存账号与配置。无需 Kubernetes、外部数据库或单独的仪表盘。

- 同一域名下挂载静态前端、保留真实资源错误，按路径、方法、请求头及查询条件向后端分流。
- 代理 HTTP/1.1、HTTP/2、HTTPS、WebSocket、SSE、gRPC、TCP、UDP 和基于 SNI 的 TLS 透传。
- 给服务、路由和策略添加中文备注，配置 IP 与 CIDR 黑白名单、跨域、前缀重写与重定向。按权重和主备调度上游。可精确匹配单一接口，按百分比或[可信来源稳定灰度](./docs/03-config/06-affinity.md)，按需保持上游节点。
- 按服务、接口和路由查看流量与错误。区分 HTTP 耗时、TCP、UDP、TLS 和 WebSocket 会话时长，按传输进度查看长流的分钟流量，可选[跨重启小时合计](./docs/05-maintenance/12-hourly.md)，从日志核对 gRPC 业务结果。
- 在[服务管理](./docs/11-hosts/05-service.md)配置探活 Host、单次尝试时限和节点排空。可用[容器发现](./docs/05-maintenance/06-discovery.md)生成草案，也可在主机上单独批准并启动节点同步。无需给网关挂载 Docker 套接字。
- 为 HTTP 监听器配置可信前置代理，按服务限制并发和响应体空闲时间。按需生成请求 ID，通过概览区分服务满载、回源超时和上游错误。
- 在业务策略中按调用方授权，[批量预览绑定与解绑](./docs/11-hosts/11-bindings.md)，限制请求频率和并发数，支持并行轮换凭据、模型别名白名单和已知 Token 软限。
- 按需安装[独立 Rust 插件](./docs/10-developer-api/04-plugins.md)，对接自己的认证系统、记录用量或演练[点数预留与结算](./docs/10-developer-api/06-credits.md)。默认不启动插件进程，示例不处理真实款项。
- 可按路由启用 [AI 网关](./docs/03-config/03-ai-gateway.md)，同一模型别名跨多家供应商分流。内置 OpenAI 兼容、Anthropic 和 Gemini 协议转换，支持聊天、向量和无状态文本 Responses，按任务和[能力](./docs/03-config/04-ai-capabilities.md)选择部署，按并发、请求数和已上报 Token 限制新请求。
- 用[请求样例](./docs/11-hosts/04-simulation.md)对照线上与草案的选路和策略，遇到并发变更时[逐项合并草案](./docs/11-hosts/09-merge.md)。通过发布历史回滚，用[审计检索](./docs/11-hosts/10-audit.md)核对操作。
- 在“用户与权限”绑定 OIDC 身份，在“访问密钥”按用途给 MCP、Skill 和自动化客户端授予管理 API 权限。通过[本机 MCP 连接器](./docs/10-developer-api/08-mcp.md)按需读取运行概况、近期流量、推理和插件汇总，不新增网络端口。暂未提供独立 Skill 连接器。

当前版本处于首版验证阶段，采用 [MIT 许可](./LICENSE)。可查阅[工程进度与实测数据](./PROGRESS.md)、[下一阶段任务](./docs/09-archive/plans/2026-12-31-next-stage.md)和[持续集成记录](https://github.com/xjfyt/GatePine/actions/workflows/ci.yml)。

## 二、在本机运行

在 macOS 或 Linux 上准备 Rust 1.97.1、Node.js 24 和原生构建工具。从仓库根目录运行以下命令。构建后的 Rust 程序已内嵌管理页面。

```sh
npm --prefix web ci
npm run web:build
cargo run --locked --release
```

打开 [127.0.0.1:9080](http://127.0.0.1:9080/)，创建自己的管理员账号。没有默认密码。首次启动业务监听器为空。镜像构建和首次初始化令牌见[单机 Docker 部署](./docs/06-build/01-docker.md)。

## 三、继续使用和开发

从一次混合站点发布进入网关管理。按需阅读下表中的专题。

| 目标 | 文档 |
|---|---|
| 发布一个站点 | [快速开始](./docs/02-getting-started/01-quick-start.md) · [控制台](./docs/11-hosts/01-console.md) |
| 对照配置或搬迁 | [配置说明](./docs/03-config/01-configuration.md) · [混合示例](./examples/mixed-site.json) · [迁移](./docs/05-maintenance/02-migration.md) |
| 管理登录与授权 | [单点登录](./docs/03-config/02-single-sign-on.md) · [访问密钥](./docs/10-developer-api/02-access-keys.md) |
| 自动化管理 | [管理 API](./docs/10-developer-api/01-management-api.md) · [OpenAPI](./docs/10-developer-api/openapi.yaml) |
| 查运行与故障恢复 | [运维手册](./docs/05-maintenance/01-operations.md) · [证书轮换](./docs/05-maintenance/03-certificates.md) |
| 参与开发 | [文档中心](./docs/README.md) · [架构](./docs/01-overview/01-architecture.md) · [协作规范](./AGENTS.md) · [回归测试](./docs/08-progress/00-overview.md) |
