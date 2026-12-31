# 普通代理选择回源 Host

> **状态** — CURRENT。服务级 Host 选择已在隔离环境回放，切换前仍需核对目标站点
> **对应代码**
> - `src/model.rs`、`src/routing/validation.rs` — 服务配置、字面量和互斥约束
> - `src/proxy/client.rs`、`src/pool.rs` — 请求主机、连接复用和服务换版
> - `scripts/migrate.py`、`scripts/migration-compare.py` — 离线草案与同端口回放
>
> **维护提示** — HTTP 地址解析、连接键、服务选择或导入器变化时重新核对
> **最后验证** — 2027-01-01，核对 Linux x86_64、macOS Arm64、上游文档及[同端口回放结果](../../05-maintenance/10-rehearsal.md)

## 一、实际差异和借鉴

在 Linux x86_64 隔离容器内，先后让 NGINX 1.30.9 和 GatePine 监听同一个回环端口，回源到同一服务。初次 16 项中有 7 项不同。向 `/host` 发送带非默认端口的 Host 时，NGINX 使用 `proxy_set_header Host $host` 移除了端口，旧转换器使用 `preserveHost` 保留了端口。上游以主机分站时，TCP 建连成功也可能返回另一个站点的内容。

- [NGINX 的 proxy_set_header](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_set_header) 与 [变量 $host](https://nginx.org/en/docs/http/ngx_http_core_module.html#var_host) 会区分客户端原始字段、解析后的主机以及回退的服务名。只迁移 GatePine 接受的请求形态，不添加缺失主机回退。
- [Higress 通过注解重写 Host](https://higress.io/docs/latest/user/annotation-use-case/) 使用 `higress.io/upstream-vhost` 指定后端接收的主机。GatePine 将常量放入服务，配置多个虚拟站点时建立独立服务，不引入集群资源或注解运行时。
- [Envoy 路由动作](https://www.envoyproxy.io/docs/envoy/latest/api-v3/config/route/v3/route_components.proto#config-route-v3-routeaction) 将 `host_rewrite_literal` 和其他主机来源设为互斥。GatePine 只接受经过验证的字面量或已解析的客户端主机。无外部模板、正则提取和任意请求头插值。

## 二、服务约定

同一服务在请求重试、切换节点和协议升级时使用同一条规则。将 HTTP 主机和目标地址分开，避免改变拨号、TLS 和探活。

| 选择 | 数据与边界 |
|---|---|
| 目标节点 | 沿用默认行为，直接使用节点，默认路径不分配新的主机字符串 |
| 客户端原始 Host | 沿用 `preserveHost=true`。HTTP/1 回源仍省略协议默认端口，迁移 `$http_host` 时单独核验 |
| 客户端主机名 | `hostHeader.mode=requestName`，取请求已校验的 Host 或 authority 的主机部分，转 ASCII 小写并去掉末尾的点和端口，保留 IPv6 方括号 |
| 指定 Host | `hostHeader.mode=fixed`，`value` 为一个主机字面量，可带有效数字端口。保留大小写和显式默认端口 |

新配置仅用于普通 HTTP、HTTPS 或 h2c 回源，可开启被动用量观察。拒绝同时开启 `preserveHost`，也拒绝对 AI 目标、聚合读取服务或四层服务设置此字段。缺省字段不改变旧快照的序列化。旧实例无法理解新选项，降级前先清除新增字段并验证回源结果。

## 三、边界与验收

1. 保持客户端访问控制、路由、转发来源、拨号地址和 `serverName` 不变。健康检查显式按 `healthHost` 设置。指定 Host 不会自动改变证书校验名。禁止把新字段当作通用出站目的地址。
2. 请求的 HTTP/1 Host 与 HTTP/2 authority 各自符合所选规则。连接键仍受现有容量限制，切换配置时不串用不同的主机语义。发布前后检查实际回源，回滚旧快照时检查已建立连接。
3. 核对 IPv6、尾点、大小写、默认与非默认端口、无效值、请求重试、升级及冲突服务。控制台在窄屏下能看见模式和值，存盘、编辑备注及重新加载时保留原选择。
4. 迁移命令只生成草案。固定字面量、`$host` 和 `$http_host` 单独处理。其他变量、拼接、无法还原继承或冲突的配置按跳过项列出。保持原有路径、来源限制和跳转规则。已知差异也应使严格等价检查失败。
