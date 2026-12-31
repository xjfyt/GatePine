# GatePine 文档中心

> **维护提示** — 增删页面、调整目录或更换维护入口时更新导航
> **最后验证** — 2027-01-01

## 一、按任务查阅

部署新实例先看快速开始和配置说明。调整网站或端口转发时核对流量处理与控制台操作。通过自动化管理实例时以管理 API 的权限和版本约定为准。

| 分区 | 入口 | 查阅内容 |
|---|---|---|
| 00 | [文档与提交规范](./00-doc-rules.md) | 文档维护、触发表和 Git 提交格式 |
| 01 | [整体架构](./01-overview/01-architecture.md) | 进程边界、代理引擎、资源模型与运行时 |
| 02 | [快速开始](./02-getting-started/01-quick-start.md) | 从首次启动到站点发布 |
| 03 | [配置说明](./03-config/01-configuration.md) | 字段、默认值、依赖关系与校验 |
| 03 | [单点登录](./03-config/02-single-sign-on.md) | OIDC 配置、本地账号绑定与故障恢复 |
| 03 | [AI 网关接入](./03-config/03-ai-gateway.md) | 部署、协议和模型别名、回环示例与限制 |
| 03 | [模型能力与调度](./03-config/04-ai-capabilities.md) | 部署声明、用量覆盖和切换原因 |
| 03 | [供应商兼容清单](./03-config/05-providers.md) | 预设、协议替身和真实账号验证的差别 |
| 03 | [稳定灰度与节点保持](./03-config/06-affinity.md) | 按可信 IP 分流、按已认证调用方选点与切回 |
| 03 | [只读 JSON 聚合](./03-config/07-aggregate.md) | 服务路径许可、并行读取、结果和错误约定 |
| 04 | [流量处理](./04-modules/01-data-plane.md) | 路由、反代、静态文件、四层转发与资源限制 |
| 04 | [SSE 与长流](./04-modules/02-streaming.md) | 增量分帧、背压、缓冲回收和结束语义 |
| 04 | [地址与探活](./04-modules/03-dns.md) | 域名地址变更、HTTP 探活主机与 TLS |
| 04 | [可选本机扩展](./04-modules/04-extensions.md) | 插件安装、策略、运行边界和故障处理 |
| 04 | [上游维护](./04-modules/05-maintenance.md) | 节点摘流、在途请求和回源超时 |
| 04 | [LLM 计量](./04-modules/06-llm-metrics.md) | 首字节与有效输出、长流活动及用量可信范围 |
| 04 | [UDP 会话](./04-modules/07-udp.md) | 报文预算、回包、拥塞与多地址监听 |
| 05 | [运维手册](./05-maintenance/01-operations.md) | 运行检查、权限边界、数据保护与故障恢复 |
| 05 | [迁移工具](./05-maintenance/02-migration.md) | 现有配置的分析范围、操作命令与人工复核项 |
| 05 | [证书轮换](./05-maintenance/03-certificates.md) | 外部签发、证书导入和客户端验证 |
| 05 | [性能验证](./05-maintenance/04-performance.md) | 本机采样、压测口径与长稳检查 |
| 05 | [长流负载验证](./05-maintenance/05-stream-bench.md) | 高并发、长时间输出、慢读、取消与换版 |
| 05 | [Docker 发现](./05-maintenance/06-discovery.md) | 筛选标签、预览、核准范围、按组同步和版本冲突恢复 |
| 05 | [恢复预检](./05-maintenance/07-recovery.md) | 冷复制、完整性、外部依赖与新目录恢复 |
| 05 | [固定到达率测试](./05-maintenance/08-fixed-rate.md) | 对比客户端调度、漏发和双方端到端延迟 |
| 05 | [真实客户端验收](./05-maintenance/09-clients.md) | PostgreSQL、MySQL、Redis 与 SSH 的切换、断开、重连和超时 |
| 05 | [按站迁移和回切演练](./05-maintenance/10-rehearsal.md) | 离线输入、人工确认、隔离发布、持有流与回退 |
| 05 | [热点迁移和回收](./05-maintenance/11-shift.md) | 目标切换前后的池键、描述符、调度和尾延迟 |
| 05 | [按小时回看](./05-maintenance/12-hourly.md) | 可选小时合计、采样缺口、资源上限和故障恢复 |
| 05 | [Prometheus 指标与排查](./05-maintenance/13-prometheus.md) | 服务保护、节点、插件和采集上限 |
| 05 | [同址多站探活](./05-maintenance/14-health-switch.md) | 主机名、证书名和 HTTP/2 独立检查 |
| 05 | [选点微基准](./05-maintenance/15-affinity-bench.md) | 对比轮询、节点保持和故障重试 |
| 05 | [长流内存与分配设置](./05-maintenance/16-stream-memory.md) | 核对排空和驻留内存，独立启用或撤销容器覆盖 |
| 05 | [函数参数长流对照](./05-maintenance/17-stream-tools.md) | 大定义、持续参数、完成快照、慢读和内存 |
| 05 | [聚合容量与隔离验证](./05-maintenance/18-aggregate.md) | 取消、慢读、高峰、排空与普通代理对照 |
| 05 | [分片用量观察对照](./05-maintenance/19-observation.md) | 普通文本、中文、短转义和 Unicode 转义的内存、CPU 与计量 |
| 05 | [多路模型长流](./05-maintenance/20-stream-scale.md) | 逐批建流、网关与驱动高水位、512 路大首段的失败样本 |
| 06 | [容器部署](./06-build/01-docker.md) | 构建镜像、容器网络与数据卷 |
| 06 | [容器插件示例](./06-build/02-plugins.md) | 独立构建、套接字权限、切换与回退 |
| 06 | [精简容器镜像](./06-build/03-compact.md) | 可选构建、同架构核对、DNS 和同卷回切 |
| 07 | [设计借鉴](./07-inspired/00-overview.md) | 外部资料、技术取舍与适用范围 |
| 08 | [工程进度](./08-progress/00-overview.md) | 已完成验证与尚待核实的能力 |
| 08 | [单机网关与扩展验收](./08-progress/01-gateway.md) | 上游、静态资源、真实客户端、长流、插件与浏览器覆盖 |
| 09 | [单机网关与扩展实施计划](./09-archive/plans/2027-01-01-gateway.md) | 长连接、上游、站点排障、可选扩展和工程验证 |
| 09 | [下一阶段任务清单](./09-archive/plans/2026-12-31-next-stage.md) | 问题复现、功能缺口、优先级与验收条件 |
| 09 | [历史归档](./09-archive/00-overview.md) | 日期计划、设计与核验记录 |
| 10 | [管理 API](./10-developer-api/01-management-api.md) | 鉴权、请求与响应、配置发布及回滚 |
| 10 | [访问密钥](./10-developer-api/02-access-keys.md) | 客户端授权范围、有效期、轮换与撤销 |
| 10 | [模型调用 API](./10-developer-api/03-ai-api.md) | 业务路由鉴权和数据面契约 |
| 10 | [Rust 插件开发](./10-developer-api/04-plugins.md) | 版本化本机协议、SDK 与计量示例 |
| 10 | [创建独立 Rust 插件](./10-developer-api/10-plugin-starter.md) | 生成最小工程、替换认证与结算方法、检查套接字 |
| 10 | [路由试算与对照](./10-developer-api/05-simulation.md) | 可重复样例、来源策略、灰度和发布前差异 |
| 10 | [只读检查插件](./10-developer-api/07-plugin-check.md) | 安装检查、能力声明、兼容与故障排查 |
| 10 | [本机 MCP 连接器](./10-developer-api/08-mcp.md) | 只读运行概况、近期流量、推理和插件汇总，支持取消和撤销 |
| 10 | [临时站点授权 API](./10-developer-api/09-site-grants.md) | 预览、签发、撤销及独立只读摘要 |
| 10 | [点数插件示例](./10-developer-api/06-credits.md) | 原子预留、幂等终态、过期释放与重启后按请求只读对账 |
| 11 | [控制台](./11-hosts/01-console.md) | 导航、管理操作与界面状态 |
| 11 | [站点详情](./11-hosts/02-sites.md) | 按域名查看线上状态、查看草案和复制站点 |
| 11 | [运行诊断](./11-hosts/03-observability.md) | 识别连接池压力、请求终态和故障来源 |
| 11 | [发布样例](./11-hosts/04-simulation.md) | 保存脱敏输入、试算与核对变更 |
| 11 | [上游服务](./11-hosts/05-service.md) | 配置探活主机、超时与维护节点 |
| 11 | [策略与插件](./11-hosts/06-policies.md) | 调用方预算、批量绑定与本机扩展 |
| 11 | [模型运营](./11-hosts/07-ai-dashboard.md) | 能力筛选、请求轨迹、流状态和延迟 |
| 11 | [续期状态](./11-hosts/08-renewal.md) | 核对最近检查、失联、发布结果与 TLS 验证 |
| 11 | [临时查看一个站点](./11-hosts/09-site-view.md) | 选择入口与域名、复制、清除和撤销 |
| 11 | [比较并合并草案](./11-hosts/09-merge.md) | 基线、线上版本与本地修改的冲突处理和恢复副本 |
| 11 | [审计检索](./11-hosts/10-audit.md) | 按账号、事件和时间检索，稳定分页与失效刷新 |
| 11 | [批量绑定策略](./11-hosts/11-bindings.md) | 选路由、顺序、冲突和共享引用预览 |
| 11 | [概览与历史图](./11-hosts/12-dashboard.md) | 指标口径、异常入口与低频错误 |
| 11 | [定位单次请求](./11-hosts/13-request-diagnosis.md) | 站点、模型决策与访问记录联查 |
| 11 | [配置接口聚合](./11-hosts/14-aggregate.md) | 选择必需和可选数据源，核对授权、试算与发布 |

## 二、核对当前状态

正式编号页面描述当前代码对应的行为。归档记录计划和历史依据。性能目标、开发环境实测与发行包验收分开记录。协作要求见[仓库约定](../AGENTS.md)。
