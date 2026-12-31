# 管理 API

> **对应代码**
> - `src/admin.rs` — 管理路由、响应、角色检查与就绪探针
> - `src/auth.rs`、`src/auth/login.rs`、`src/auth/accounts.rs` — 登录、凭据及账号管理
> - `src/auth/keys.rs`、`src/auth/usage.rs` — 访问密钥、授权范围和使用统计
> - `src/oidc.rs`、`src/oidc/provider.rs`、`src/oidc/state.rs`、`src/auth/federation.rs` — OIDC 回调、短期凭据与本地账号绑定
> - `src/model.rs`、`src/affinity.rs`、`src/routing/simulation.rs` — 配置模型、稳定分组与路由试算
> - `src/routing/validation/aggregate.rs`、`src/aggregate/stats.rs`、`scripts/check-aggregate.py` — 聚合许可、计数与契约回归
> - `src/acl.rs`、`src/policy/validate.rs`、`src/policy/compiled.rs`、`src/policy/cors.rs`、`src/web.rs` — 服务访问限制、请求头与响应头、CORS 和灰度选路
> - `src/acl/trusted.rs`、`src/policy/consumer.rs` — 来源解析、调用方身份与共享额度
> - `src/pool/limits.rs`、`src/proxy/guarded.rs` — 服务回源并发和响应正文空闲限制
> - `src/proxy/client.rs`、`src/proxy/http1.rs`、`tests/test_host_contract.py` — 回源 Host 契约、回源池注册表和空闲连接余量
> - `src/pool.rs`、`src/pool/dns.rs` — 节点维护、探活、地址切换及在途计数
> - `src/plugins.rs`、`src/plugins/reports.rs`、`src/plugins/observations.rs` — 本机插件绑定、授权、完成事件和按 ID 观测
> - `src/admin/audit_page.rs`、`src/history/audit.rs` — 审计检索、游标和跨库分页
> - `src/runtime.rs`、`src/history.rs`、`src/history/operations.rs` — 预览、发布、版本、操作记录与审计
> - `src/tls.rs`、`src/tls/renewal.rs`、`src/metrics.rs`、`src/metrics/dashboard.rs`、`src/metrics/targets.rs` — 证书、续期回执和统计
> - `src/metrics/export.rs`、`src/metrics/live.rs`、`src/stream.rs`、`src/proxy.rs`、`src/web/grpc.rs` — 监控导出、会话与 RPC 终态
> - `src/metrics/hourly.rs`、`src/metrics/hourly/store.rs` — 小时合计、覆盖范围和持久化状态
> - `src/llm.rs`、`src/llm/usage.rs` — 推理服务的响应与用量统计
> - `src/ai.rs`、`src/ai/validation.rs`、`src/ai/capabilities.rs`、`src/ai/stats.rs`、`src/ai/stats/decisions.rs` — AI 部署校验、选择与计数
> - `src/main.rs`、`src/stream/udp.rs` — 业务并发参数和 UDP 会话限制
>
> **维护提示** — 调整路径、权限、字段、默认值或错误处理时，连同同目录的 OpenAPI 定义和控制台调用方一起核对
> **最后验证** — 2027-01-01，macOS arm64 通过既有 OpenAPI 与示例校验。回环核对试算、发布、证书回执、插件错误、四层会话、WebSocket、gRPC 及 Prometheus 文本与 JSON 指标。回源 Host 的 5 种选择已在回环网关校验。按 ID 查询插件状态、撤下后的授权、`affinity` 与只读 JSON 聚合通过隔离回归。临时站点查看已在 macOS ARM64 和 Linux x86_64 回环核对角色、换版、撤销及只读字段。其余环境与未覆盖范围见[工程进度](../../PROGRESS.md)

## 一、确认管理入口

按任务配置可参考[访问密钥](./02-access-keys.md)与[单点登录](../03-config/02-single-sign-on.md)。指标响应的 `startedAt` 表示本次网关进程统计开始时间，分钟图表据此排除启动之前的空白窗口。

管理端默认使用 `http://127.0.0.1:9080`。可用 `--admin` 或 `GATEPINE_ADMIN` 改变监听地址。该端口直接提供 HTTP，跨主机访问时应在受控管理网络中使用加密通道。下文除 `/healthz` 外，路径都以 `/admin/v1` 为前缀。[OpenAPI 3.1 接口定义](./openapi.yaml)列出了完整路径、请求体和返回类型。

管理接口用于发布 AI 配置、读取部署统计。应用调用模型时应按 [AI 业务 API](./03-ai-api.md) 选择业务监听地址和业务凭据，单独生成客户端。

在默认地址执行以下只读检查。第一个请求返回 `initialized`、`requiresBootstrapToken` 和 `version`。第二个请求只返回状态码，`200` 表示运行快照就绪，`503` 表示尚未就绪。空配置也可以就绪，因此还需单独验证业务入口和上游。

```bash
curl -fsS http://127.0.0.1:9080/admin/v1/status
curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:9080/healthz
```

## 二、建立身份并选择权限

### 1、本地登录和权限

首次使用时检查 `GET /status`。若 `initialized` 为 `false`，用 `POST /bootstrap` 提交 `username`、`password` 建立管理员。已配置非空 `GATEPINE_BOOTSTRAP_TOKEN` 时必须同时提交 `bootstrapToken`。未配置令牌时只能从回环地址直连，携带 `Forwarded`、`X-Forwarded-For` 或 `X-Real-IP` 的连接无法按本机初始化。远程看到 `requiresBootstrapToken` 为 `true` 时，应先核对服务端是否配置了初始化令牌。

已设置本地密码的账号用 `POST /login` 提交账号和密码。初始化和登录都返回 `token`、`username`、`role`。每次鉴权仅发送一个 `Authorization` 请求头，使用 `Bearer` 方案。会话有效期 12 小时，每个账号最多保留 16 个会话。访问密钥使用同一 Bearer 方案，并按单独授予的权限访问管理 API。业务侧的 `X-API-Key` 由路由策略独立校验。

登录后调用 `GET /me` 获取当前的 `username` 和 `role`。登录会话还可获得 `draftOwnerId`，即 32 位小写十六进制的草案归属标识。凭访问密钥调用时没有该字段。标识只能用于比对草案归属，不能用于登录或授权。同名账号重建、修改角色或密码、停用状态或 OIDC 绑定变化时，标识会更新。恢复未发布的草案前应核对实例、账号、标识和当前编辑权限。标识缺失或变化时不得按用户名自动恢复。

| 凭证与身份 | 允许的操作 |
|---|---|
| 无管理凭据 | `GET /healthz`、`GET /status`、`POST /bootstrap`、`POST /login` 和三个 `/oidc/` 接口。初始化和单点登录另有来源或凭据要求 |
| 所有登录角色，包括 `viewer` | `GET /me`、`POST /logout`、读取配置和历史、预览、试算、查看证书、审计及统计 |
| `operator` 和 `admin` | 额外允许 `POST /publish`、`POST /rollback`、`GET /operations/{operationId}` |
| `admin` 登录会话 | 额外允许 `POST /certificates/import` |
| 仅 `admin` 登录会话 | `GET /users`、`PUT /users/{username}`、`DELETE /users/{username}`、`GET /tokens`、`POST /tokens`、`POST /tokens/{id}/rotate`、`DELETE /tokens/{id}`，以及临时站点授权的列表、预览、签发和撤销 |
| 仅临时站点凭证 | `GET /site-status`，只读指定监听器和精确域名的配置摘要 |

### 2、配置 OIDC 单点登录

先通过 `POST /bootstrap` 建立本地管理员。启用 OIDC 时设置 `GATEPINE_OIDC_ISSUER`、`GATEPINE_OIDC_CLIENT_ID`、`GATEPINE_OIDC_CLIENT_SECRET` 与 `GATEPINE_OIDC_REDIRECT_URI`。在身份提供方注册同一回调地址，例如 `https://gateway.example.org/admin/v1/oidc/callback`。发行方与回调地址使用 HTTPS，`localhost` 或回环 IP 可使用 HTTP。上述四项全部留空时关闭 OIDC，缺少部分参数会使启动失败。`GATEPINE_OIDC_LABEL` 可调整登录按钮文字，默认“企业登录”，最多 64 个字符。

1. 已初始化且已配置 OIDC 时，`GET /status` 的 `oidc` 对象提供 `issuer`、`label` 与 `loginUrl`。浏览器访问 `GET /oidc/login` 后以 `303` 跳到身份提供方，登录流程有效期为 5 分钟。
2. 身份提供方将浏览器带回 `GET /oidc/callback`，带上 `code`、`state` 和可选的 `iss`。如提供 `iss`，值必须与发行方完全一致。服务端检查回调和流程 Cookie，成功后以 `303` 跳转到 `/#oidc`，失败跳转到 `/#oidc-error`。
3. 成功后浏览器在 60 秒内同源调用 `POST /oidc/exchange`，可留空请求体或像控制台一样发送 `{}`，允许携带同源 Cookie。`Origin` 必须与回调地址同源。一次性凭据由浏览器通过 HttpOnly Cookie 传递，兑换成功返回 `token`、`username` 和本地 `role`。凭据失效需重新发起登录。

两个 HttpOnly Cookie 均限定在 `/admin/v1/oidc` 路径，HTTPS 回调另设 `Secure`。流程 Cookie `gp_oidc_flow` 使用 `SameSite=Lax`，交换 Cookie `gp_oidc_ticket` 使用 `SameSite=Strict`。两类临时数据各最多保留 256 条，进程重启会使未完成的登录失效。身份提供方需支持授权码流程及 PKCE，令牌端点优先使用 `client_secret_basic`，也支持 `client_secret_post`。发起登录时若身份提供方不可用或流程容量耗尽，返回 `503`。

OIDC 默认只允许已绑定且已启用的账号登录。显式设置 `GATEPINE_OIDC_AUTO_PROVISION=true` 后，首次出现且通过验证的身份可自动创建无本地密码的 `viewer`。解绑或删除账号后，原主体无法自动重建，管理员可以手动重新绑定。变更发行方或关闭 OIDC 后重启，旧发行方的 SSO 会话会被撤销。仅依赖该发行方、无本地密码的账号也会失去访问密钥。本地密码登录的会话保留。

### 3、维护账号

账号名为 1 至 64 个英文字母、数字、点、下划线或短横线，排除 `.` 和 `..`。新密码为 12 至 256 个字符且不能全为空白。`PUT /users/{username}` 要求 `role`，省略 `disabled` 或传 `null` 时新账号默认启用，已有账号保留原状态。新建时可设置 `createOnly` 为 `true` 防止覆盖同名账号，必须提供密码或有效的 OIDC 绑定。更新时省略密码即可保留原密码。

- `GET /users` 返回 `username`、`role`、`disabled` 和 `hasPassword`，已绑定时另有 `oidcIssuer`、`oidcSubject`。保存成功的响应仅含前三项。
- 绑定由发行方和主体 `sub` 共同标识，区分大小写。提交 `oidcSubject` 时使用当前配置的发行方。主体须为 1 至 255 个可打印 ASCII 字符，首尾不能有空格。单个主体只能关联一个账号。
- 省略 `oidcSubject` 或传 `null` 保留原绑定，传空字符串解绑。无本地密码的账号须在解绑前或同一次保存时设置密码。
- 修改密码、角色、停用状态或绑定会撤销该账号的全部会话和访问密钥。修改当前账号后可能需要重新登录。实例必须保留至少一名已启用且设有本地密码的管理员。

### 4、签发和轮换访问密钥

控制台的“访问密钥”菜单和 `/tokens` 管理接口仅供 `admin` 登录会话使用。访问密钥供自动化客户端调用管理 API，任何角色的密钥都不能管理账号或密钥。业务路由的 API Key 仍在访问策略中配置。`kind` 的 `automation`、`mcp`、`skill` 仅标记用途，不会改变权限或启用 MCP、Skill 协议。

`POST /tokens` 需要 `name` 和 `role`。名称去除首尾空白后为 1 至 64 个字符，不能含控制字符。`ttlDays` 为 1 至 90 的整数。建议显式传入 `scopes`，以下请求只向监控采集器开放统计数据，含近期访问日志。

```json
{"name":"monitor","role":"viewer","kind":"automation","ttlDays":30,"scopes":["metrics:read"]}
```

| 权限 | 最低角色 | 允许的管理操作 |
|---|---|---|
| `metrics:read` | `viewer` | `GET /metrics`、`GET /metrics/plugins`、`GET /metrics/hourly`、`GET /metrics/prometheus` |
| `config:read` | `viewer` | `GET /config`、`GET /revisions`、`GET /revisions/{revision}`、`POST /preview`、`POST /simulate`、`POST /simulate/compare`、`GET /certificates` |
| `audit:read` | `viewer` | `GET /audit`、`GET /audit/page` |
| `config:write` | `operator` | `POST /publish`、`POST /rollback`、`GET /operations/{operationId}`。可单独授予。发布和回滚成功时返回完整配置，操作查询仅返回状态与版本信息 |
| `certificates:write` | `admin` | `POST /certificates/import`。启用证书仍须发布配置 |

`operator` 可选 `viewer` 的全部权限，`admin` 可选全部五项。提供 `scopes` 时至少选一项，不得重复或超出角色上限。`kind`、`ttlDays`、`scopes` 均不接受显式 `null`。有效密钥无需额外授权即可调用 `GET /me` 和 `POST /logout`，前者返回的用户名是 `token:<id>`，后者会撤销当前密钥。

**兼容旧调用时注意默认授权。** 只提交 `name` 与 `role` 仍可签发，默认用途 `automation`，有效期 90 天。省略 `scopes` 会授予角色下的全部可用权限。已有旧密钥保留原角色权限，归类为 `automation`。控制台新建表单默认选择 `viewer`、`mcp`、30 天和 `metrics:read`，显式发送所选权限。

| 生命周期 | 行为 |
|---|---|
| 签发 | `POST /tokens` 返回 `id` 与 `token`，实例最多保留 256 个有效密钥。明文仅在签发或轮换当次响应可见，勿写入日志、浏览器本地存储或截图 |
| 查询 | `GET /tokens` 仅列有效密钥，返回 `id`、`name`、`owner`、`role`、`kind`、`scopes`、`createdAt`、`expiresAt`、`lastUsedAt`、`useCount`。未使用时 `lastUsedAt` 为 `null`。计数按成功认证的请求累计，含 `GET /me`，不代表操作成功次数。通常约 5 秒批量写入，查询列表时先刷新。异常退出可能丢失尚未写入的统计 |
| 轮换 | `POST /tokens/{id}/rotate` 无需新参数，控制台确认后发送 `{}`，返回 `id` 和新的 `token`。旧值立即失效，重置使用统计，保留 ID、名称、所有者、角色、权限、用途及原创建和到期时间。审计动作是 `token.rotate` |
| 撤销 | `DELETE /tokens/{id}` 撤销指定密钥。对过期、已撤销或不存在的密钥发起轮换返回 `404` |

### 5、临时查看已发布的单一站点

使用 `admin` 登录会话调用 `GET /site-grants` 获取当前版本与有效授权。用 `POST /site-grants/preview` 核对一个监听器和精确域名，在同一版本通过 `POST /site-grants` 签发短期只读凭证。任意管理员会话均可用 `DELETE /site-grants/{id}` 撤销。管理访问密钥不能管理这些授权。

访客凭临时凭证调用 `GET /site-status`。只返回该站点的路由类型计数、已载入证书时间和到期时间等摘要。该凭证无实例级权限，不能用于 `GET /me`。成功发布、回滚、进程重启或签发会话失效时，旧凭证失效。具体范围、示例和失败处理见[临时站点查看](./09-site-grants.md)。

## 三、预览、试算和发布

一次发布替换实例的完整配置。先读取 `GET /config` 的 `revision`、`config` 和 `ready`，再复制并修改整个 `config`。**省略的资源集合会变为空数组，提交空对象会清空所有配置资源。** 资源字段和协议组合见[配置说明](../03-config/01-configuration.md)。

1. 将读取到的 `revision` 写入 `baseRevision`，连同候选 `config` 交给 `POST /preview`。响应包含 `changes`、`warnings`、`trustedProxyChanges` 和按模型补全默认字段的 `config`。预览会检查文件、证书和引用，临时预绑定新增或变化的监听端口。预览结束后释放临时端口，Docker 宿主机映射及外部可达性仍需单独验证。
2. 调用 `POST /simulate` 时提交候选 `config` 与 `listenerId`。HTTP(S) 需要 `host`，默认方法为 `GET`，默认路径为 `/`，可附加 `headers`、`query` 和直连来源 `peerIp`。TLS 透传用 `host` 表示 SNI。未命中也返回 `200`，此时 `action` 为 `noMatch`，`routeId` 为空。多组请求可改用 `POST /simulate/compare` 核对生效版本与草案。
3. 核对差异后向 `POST /publish` 提交相同基线、完整候选配置及 `reason`。原因去除首尾空白后须为 1 至 300 个 Unicode 码点。建议在正式提交时额外传入一次性的 `operationId`，便于中断后核对。成功返回 `revision`、`config` 和 `ready`。
4. 收到 `409` 时先区分操作标识重复和基线过期。前者按第四节查询原操作，后者重新读取配置、合并并预览。连接中断时发布任务可能仍在执行，保留草案和操作标识，避免直接重发。

[接口定义](./openapi.yaml)中的预览和发布示例假定隔离实例处于版本 0。试算示例将 `app.example.org` 的 `/api/items` 匹配到路由 `api`，目标服务为 `app`，去掉前缀后的路径为 `/items`。可以先单独试算，无需启动示例上游或发布任何配置。

批量对照提交 `baseRevision`、一份候选 `config` 和 `samples`。每批 1 至 32 项，每一项采用单次试算去掉 `config` 后的字段，紧凑 JSON 最多 32768 字节。响应按顺序返回 `results[]` 的 `before`、`after`、`changed`、`changes`。版本未激活、基线不符或计算期间换版返回 `409`，请刷新版本重算。对照与发布之间仍可能有他人修改，发布需继续校验基线。

单次与批量结果都含 `peerSource`、`policyIds` 和 `branches`。未提供来源时不会借用管理客户端地址。按分支读取 `outcome`、可推导的本地 `status` 和 `onlineChecks`，区分路由命中与最终放行。试算不发业务请求、不扣业务额度、不执行插件或校验实际凭据。字段、样例和解释见[试算请求与对照草案](./05-simulation.md)。

### 1、配置访问限制与跨域规则

以下字段放在 `config` 内的资源对象上。服务、路由和策略可各自填写 `note`，最多 512 个字符，支持中文单行文字，禁止控制字符、行分隔符和段落分隔符。

- `services[].allowIps` 和 `services[].denyIps` 各接受最多 256 个 IPv4、IPv6 地址或 CIDR。默认按实际连接对端判断，拒绝名单优先，允许名单为空时放行其余来源。HTTP 拒绝返回 `403`，四层规则在建立新会话时检查，TCP 和 TLS 拒绝时关闭连接，UDP 拒绝时丢弃数据。
- `policies[].denyIps` 与原有 `allowIps` 用于 HTTP 路由策略，单个名单最多 256 项，同样优先拒绝。代理请求先检查服务来源，再检查路由策略，两层限制都需通过。
- `policies[].corsOrigins` 最多列出 64 个不重复的规范 HTTP(S) 来源，每项最长 512 字节，不含路径、尾斜杠或默认端口。兼容旧字段 `corsOrigin`，二者不能同时非空。`*` 只能单独使用，启用 `corsCredentials` 时须列出具体来源。
- `corsMaxAge` 以秒为单位，范围 0 至 86400。0 表示不发送预检缓存时间。`corsHeaders` 至多列出 64 个预检允许的请求头名称，每项最长 128 字节，忽略大小写去重，禁止 `*`，空列表沿用默认处理。
- 未设置来源时不能启用凭据、填写正数缓存时间或设置非空预检头列表。同一路由绑定多个启用跨域的策略时，来源集合、允许的请求头集合、凭据和预检缓存时间都须一致。

要清除客户端或上游携带的字段，可将下列策略加入 `policies`，再将 `strip-debug` 加入对应路由的 `policyIds`。

```json
{"id":"strip-debug","note":"清除内部调试标记","removeRequestHeaders":["X-Debug-Mode"],"removeResponseHeaders":["X-Powered-By"]}
```

每个删除列表最多 32 个 HTTP 字段名，每个名称最多 128 字节。名称忽略大小写，删除会清除全部同名值。禁止重复，也不能在同一策略同一方向同时设置和删除同名字段。多个策略依照路由绑定顺序生效。受保护字段包括认证、Cookie、来源转发、逐跳头、跨域字段和 `Vary`。删除时额外保护 `Content-Encoding`、`Content-Range`、`Content-Type`、`Grpc-Status`、`Grpc-Message`、`Grpc-Status-Details-Bin`、`Location`、`Cache-Control`、`WWW-Authenticate` 及 `Retry-After`。

### 2、核对可信代理与来源变化

`listeners[].trustedProxies` 默认空数组。只有 HTTP(S) 监听可配置，最多 64 个 IP 或 CIDR。禁止覆盖全部 IPv4 或全部 IPv6，包括合并多条规则后覆盖全部地址。只填入实际负责覆盖或追加来源信息的前置代理地址。预览响应的 `trustedProxyChanges` 列出候选配置中启用、修改或清空此列表的监听器 ID，未变化时返回空数组。发布后对新请求生效，已建立的长连接也使用新请求对应的配置版本。

直连对端不在可信列表时，网关忽略其 `X-Forwarded-For` 对来源的声明。若直连对端可信，则按接收顺序合并多行 `X-Forwarded-For`，从右向左寻找首个非可信地址。全链可信时采用最左项。每项必须是纯 IPv4 或 IPv6 地址，不附带端口、括号或网段长度。IPv4 映射地址按 IPv4 处理。缺失、空项或格式异常返回 `400`，超过 16 项或字段值累计超过 1024 字节返回 `431`。

例如可信地址为 `192.0.2.10` 和 `192.0.2.11`，对端为 `192.0.2.11`，来源链为 `198.51.100.9, 192.0.2.10`，实际采用 `198.51.100.9`。服务、访问策略、AI 模型可见性及调用的来源判断使用同一结果。普通代理重建的 `X-Real-IP` 与 `X-Forwarded-For` 只写入选定地址。管理入口和四层转发仍按原有规则处理。路由的请求头条件匹配发生在来源解析前，不能将对原始转发头的匹配作为可信身份。

### 3、核对路径匹配、改写与灰度分流

HTTP(S) 代理、静态站点和重定向路由可用 `exactPath=true` 让 `pathPrefix` 匹配整个规范化路径。默认仍按分段前缀匹配。精确路径 `/api` 能匹配 `/api?page=2`，不能匹配 `/api/items`。查询条件由 `query` 单独判断。同一站点、相同预检优先级与路径长度下，精确匹配优先于前缀匹配。

`routes[].rewritePrefix` 用于 HTTP(S) 代理路由。启用时 `stripPrefix` 须为 `false`。替换前缀必须是规范绝对路径，最长 16384 字节，根路径以外不能以 `/` 结尾。例如将示例路由的 `stripPrefix` 改为 `false`，设置 `rewritePrefix` 为 `/internal`，`/api/items?page=2` 将转发到 `/internal/items?page=2`。试算的 `path` 只返回 `/internal/items`。

仅 `action=redirect` 可指定非零 `redirectCode`。支持 `301`、`302`、`303`、`307`、`308`，省略或设置 `0` 时实际返回 `307`。`POST /simulate` 命中重定向时，管理接口仍返回 `200`，响应体额外包含实际生效的 `redirectCode`。其余动作和未命中时省略该字段。试算的 `target` 隐去重定向地址中的查询串与片段。将接口定义中的试算请求路径改为 `/old`，可验证 `legacy` 路由返回 `redirectCode=308`、`target=/api/items`。

需要[同站补尾斜杠](../03-config/01-configuration.md)时，可为重定向路由显式设置 `redirectKeepQuery=true`。默认关闭，关闭时读取配置和试算均省略该字段。启用后要求目标是以单个 `/` 开头、不含 `?` 或 `#` 的站内绝对路径，策略不得覆盖或移除 `Location`。业务请求的非空查询串原样附加，保留重复参数、顺序和编码。合成的响应头值超过 16,384 字节返回 414，查询串字符或百分号编码不合法返回 400。两种情况都不发重定向。

试算或比较命中这类路由时，`redirectCode` 和 `redirectKeepQuery` 描述配置。实际判定见 `branches[].outcome` 和 `status`，可能因校验或策略提前结束。试算的 `target` 不回显查询内容。如需验证重复参数及原始编码，在 `path` 后写完整查询串，避免使用会合并同名键的 `query` 对象。

灰度只适用于 HTTP(S) 的 `proxy` 动作。假设 `web` 已监听 HTTP，`app` 和 `trial` 是两个已存在的 HTTP 类服务，下面的路由让每个匹配请求有 10% 概率选择 `trial`。

```json
{"id":"trial-items","listenerId":"web","host":"app.example.org","pathPrefix":"/api/items","exactPath":true,"action":"proxy","serviceId":"app","canaryServiceId":"trial","canaryPercent":10}
```

- `canaryServiceId` 必须与主服务不同，`canaryPercent` 为 1 至 100 的整数。关闭时同时省略两项，或分别设为空字符串和 0。
- 主服务来源限制始终生效，即使比例为 100%。选中灰度时还要通过灰度服务的来源限制。拒绝时返回 `403`，不会改投另一服务。重试仅限本次选定服务内部的节点。
- `POST /simulate` 不进行随机抽样。命中该路由时，`target` 固定为 `app`，另返回 `canaryServiceId=trial` 和 `canaryPercent=10`。未启用灰度时省略这两项。用近期日志核对每次请求选中的服务，不能用短时间内的样本数推断配置比例。

只对 HTTP(S) 代理可选配 `routes[].affinity`。省略或传 `null` 时关闭，读取配置时省略该项。启用后，`source` 必填，`sticky` 省略时按 `false` 处理，读取配置时显式返回。配置读写权限不变，预览和试算需要 `config:read`，发布与回滚需要 `config:write`。

| `source` | 约束与效果 |
|---|---|
| `clientIp` | 必须启用灰度或设置 `sticky=true`。灰度按解析后的来源 IP 稳定分组。若开启节点保持，还在所选服务中按该来源选点 |
| `consumer` | 必须设置 `sticky=true`，并在 `policyIds` 绑定恰好一项含非空 `consumers` 的策略。按认证后的业务调用方保持节点，只允许关闭灰度或 100% 切换 |

无效组合返回 `422`。命中启用此项的路由时，单次试算和批量对照两侧的匹配结果均按各自配置给出 `affinity`。只有确定来源的 IP 灰度样例通过主服务来源检查后，才附加 `affinity.candidateServiceId`。此字段仅出现在试算结果中，不得回填到配置。示例及回退见[稳定灰度与节点保持](../03-config/06-affinity.md)。

`routes[].requestId` 默认关闭，仅适用于 HTTP(S) 监听。启用后，请求命中路由时生成 UUID v4，并在业务响应的 `X-Request-ID` 与近期日志中使用同一值。代理和 AI 回源也会携带该标识，聚合子请求不携带。既有同名头会被覆盖。命中后在本地拒绝的请求也会返回该标识。未命中路由时不生成。管理 API 使用独立的请求标识。

### 4、绑定调用方与请求额度

在 `policies` 中加入下列策略，再将其 ID 放进允许访问的路由的 `policyIds`。示例中的调用方可以在同一策略绑定的多个路由间共用额度，访问 AI 路由时只允许公开别名 `chat`。普通 HTTP 路由使用 `X-API-Key`，认证后移除此头，业务自己的 `Authorization` 仍按代理规则处理。AI 路由还接受 Bearer 形式的业务密钥，不能同时提交两种凭据。

```json
{
  "id": "clients",
  "consumers": [{
    "id": "reports",
    "note": "日报生成任务",
    "keyEnvs": ["GATEPINE_KEY_REPORTS_A", "GATEPINE_KEY_REPORTS_B"],
    "models": ["chat"],
    "rpm": 60,
    "maxConcurrency": 4,
    "tpm": 10000
  }]
}
```

| 字段 | 默认值和限制 |
|---|---|
| `consumers` | 默认空数组。每个策略至多 64 个，整份配置至多 1024 个。同一路由最多绑定一个含调用方的策略，且不能同时使用非空 `apiKeyEnv` |
| `id`、`note` | ID 在策略内唯一，必填，1 至 64 个 ASCII 字母、数字、点、下划线或连字符，不能为 `.` 或 `..`。备注可选，规则与策略备注相同 |
| `keyEnvs` | 必填 1 至 4 个环境变量名，同策略内不可重复。以 `GATEPINE_KEY_` 开头，后接大写字母、数字或下划线，总长不超过 128 字节 |
| `models` | 默认空数组，不额外限制模型。最多 128 个不重复的公开别名，格式同 `aiTargets[].alias`。仅 AI 路由检查 |
| `rpm` | 0 至 1,000,000，默认 0 只计量。按策略 ID 与调用方 ID 在单实例内共享，从首次准入起算 60 秒固定窗口 |
| `maxConcurrency` | 0 至 1,000,000，默认 0 关闭限制。计算该调用方已获准而未结束的 HTTP 请求，含流式响应。WebSocket 仅覆盖升级握手 |
| `tpm` | 0 至 4,294,967,295，默认 0 关闭软限额。只对 AI 路由生效。按调用方窗口累计在同一窗口准入并成功报告的输入与输出 Token，达到阈值后拒绝该窗口内新的 AI 请求 |

配置只写变量名。激活配置时，从进程环境读取凭据，值须为 1 至 4096 个不含空格的可见 ASCII 字节。轮换时先确保进程能读取新旧变量，再发布双引用。用新凭据验证后移除旧引用并重新发布。只修改外部环境文件不能改变运行进程的环境。若整组都无可用凭据，或提交的值同时对应不同调用方，返回 `503`。存在可用凭据但认证未通过时返回 `401`。

调用方额度在鉴权后判断。预检提前返回不消耗调用方额度。模型列表查询、准入后的插件拒绝和业务错误均计一次，同一业务请求切换部署不重复计数。先检查并发，再检查 AI 的 TPM，最后检查 RPM。超限返回 `429`，并发已满时 `Retry-After` 为 1 秒，TPM 或 RPM 达限时为窗口剩余秒数向上取整。已开始传输的流不会因调低额度中断。

凭据轮换、同 ID 调额保留当前窗口与在途数。删除再添加或重启进程会重新计数，删除前的旧流结束时不会计入重建的身份。调用方 TPM 不预扣，跨窗口、错误、中断和未报告完整用量时不会补扣。并发请求可能使窗口总量超过阈值。普通代理即使启用 `llm` 观察也不扣调用方 TPM。

### 5、随完整配置发布 AI 部署

`config.aiTargets` 是可选部署列表，最多 512 项。没有部署时响应省略此字段，读取方可按空数组处理。更新已有网关时应原样保留未知资源，避免旧版客户端回写配置时移除部署。字段、来源约束和凭据绑定见[接入 AI 网关](../03-config/03-ai-gateway.md)。

1. 在同一份候选快照中加入 HTTP(S) 服务、含非空 `apiKeyEnv` 或 `consumers` 的策略、绑定该策略的 `action=ai` 路由和至少一个通过 `routeId` 引用它的部署。部署的 `serviceId` 负责选择服务，路由上的 `serviceId` 留空。预览、试算和读取配置使用 `config:read`，发布与回滚使用 `config:write`。
2. 以[回环示例](../../examples/ai-loopback.json)为 `config`，试算时传入 `listenerId=demo-web`、`host=127.0.0.1`、`method=POST`、`path=/ai/v1/chat/completions`。命中后 `action` 为 `ai`，`routeId` 和 `target` 均为 `demo-ai`，`path` 为 `/v1/chat/completions`。试算不接收推理请求体，也不决定具体部署。
3. 发布后用业务密钥调用模型列表，再发起实际推理。预览会核对引用和配置约束，运行时才检查环境变量中的凭据和供应商地址。管理快照只应包含环境变量名。

`aiTargets[].task` 可限制部署接受的任务。空字符串或省略时支持聊天，`openai` 协议还可处理向量。填入 `chat`、`embeddings` 或 `responses` 后只调度指定任务，后两项仅供 `openai` 使用。`POST /v1/responses` 必须显式指定 `task=responses`。业务请求格式见[模型调用 API](./03-ai-api.md)。

`aiTargets[].capabilities` 省略或为 `null` 时使用任务默认值，空数组关闭全部可选能力。可列出 `tools`、`vision`、`jsonObject`、`jsonSchema`、`stream`、`streamUsage`，区分大小写，不允许重复。Chat 默认按协议适配器能力尝试，`streamUsage` 须同时启用 `stream`。Anthropic 不接受 `jsonObject`。向量任务不接受非空声明。

`task=responses` 默认支持普通文本和文本流。显式声明只允许 `tools`、`stream`、`jsonObject`、`jsonSchema`。业务请求使用 `text.format` 选择 JSON 对象或 JSON Schema 时，部署必须显式包含对应能力。携带函数定义的请求必须显式匹配 `tools`，包括带历史结果且 `tool_choice=none` 的请求。每轮至多一次调用，函数由应用执行。显式声明后，流式请求还须在同一部署声明 `stream`。例如 `["tools","stream","jsonSchema"]` 允许函数与流式 JSON Schema 组合。校验不通过的配置不能发布，预览不会查询供应商的模型权限。详见[模型能力筛选](../03-config/04-ai-capabilities.md)。

`aiTargets[].tpm` 范围为 0 至 1,000,000,000，默认 0，独立于 `rpm`。两者共用从首个准入请求起算的 60 秒窗口。设置为 0 会关闭对应限制，仍累计窗口数据。成功响应结束并取得完整用量后，网关将输入与输出 Token 之和记入准入窗口。达到或超过上限后，该部署暂停接收新请求。在途请求可继续，跨窗口返回的用量只计入累计值。并发、缺失用量和长流都会影响实际消耗，不能据此保证硬性计费上限。

### 6、维护上游和调整尝试时限

| 配置字段 | 启用条件与影响 |
|---|---|
| `services[].preserveHost` | 默认 `false`。为 `true` 时沿用入站主机，须省略 `hostHeader`。HTTP/1.1 可能省略回源协议的默认端口 |
| `services[].hostHeader` | 仅普通 HTTP、HTTPS、h2c 代理可用。默认省略，响应也省略。设置后按 `mode` 控制业务 Host 或 HTTP/2 的 `:authority`，与主动探活、TLS 校验名和节点地址独立 |
| `services[].healthHost` | 仅在 HTTP、HTTPS 或 h2c 已配置 `healthPath` 时可填，默认空字符串。填主机或 IP，可带端口，IPv6 用方括号。只覆盖探活 Host 或 HTTP/2 的 `:authority`，不改变业务请求、连接地址和 TLS 校验名称 |
| `services[].attemptTimeoutMs` | 0 或省略时每次尝试只受剩余总时限约束。非零时最多等到单次与剩余总时限中更早的一项。不可大于 `timeoutMs` 的有效值，后者缺省或 0 为 30000 毫秒 |
| `services[].endpoints[].drain` | 默认 `false`。设为 `true` 并发布后，新请求和重试跳过该节点，已开始的传输与主动探测保留。所有节点都不可选时 HTTP 代理返回 `503` |

修改[回源 Host](../03-config/01-configuration.md)沿用整份快照的权限。访问密钥读取和预览须有 `config:read`，发布须有 `config:write`。控制台的「客户端 Host」默认沿用 `preserveHost=true`，勾选「保留显式默认端口」后写作 `"hostHeader":{"mode":"requestAuthority"}` 且关闭 `preserveHost`。新模式保留大小写、末尾点和显式端口原写法，不补写省略的端口。「客户端主机名」写作 `"hostHeader":{"mode":"requestName"}`，「指定 Host」写作 `"hostHeader":{"mode":"fixed","value":"catalog.example.org:443"}`。预览、发布及读取返回相同的模式和固定值。恢复目标节点模式时移除 `hostHeader` 并将 `preserveHost` 设为 `false`。

预览或发布时，`hostHeader` 为 `null`、含多余字段、`fixed` 缺少有效主机、`requestName` 或 `requestAuthority` 带有 `value` 或与 `preserveHost=true` 并用均返回 422。模型部署所引用的服务和聚合路径许可非空的服务均须使用目标节点模式。跨资源引用由服务端核对。管理接口不向后端发起业务请求来测试选站结果。

业务请求选中 `requestAuthority` 服务后，入站 Host 或 `:authority` 最多 260 个 ASCII 字节。主机为有效主机名、IPv4 或带方括号的 IPv6，显式端口须为 1 至 65535 的十进制数。请求不符合要求时在策略执行和回源前返回 400。需要降级时请先发布旧版支持的模式。

例如，`timeoutMs=5000`、`attemptTimeoutMs=2000`、`retries=1` 让首个节点等候最多两秒，留出时间给符合重试条件的请求。已开始传输的正文不受该时限约束。单次时限不扩大可重试范围。维护期间按服务和节点检查 `health[].inFlight`，先排空再删除。细则见[节点维护](../04-modules/05-maintenance.md)与[探活和地址切换](../04-modules/03-dns.md)。

### 7、绑定本机授权和计量插件

在 `policies[]` 中声明可选 `plugin`。例如下列策略用本机插件授权并发送完成报告，客户端的业务凭据仍由已有内置策略处理。

```json
{"id":"accounting","plugin":{"id":"meter-v1","timeoutMs":500,"credential":"none","report":true}}
```

若使用[示例计量插件](./04-plugins.md)，路由还需有已配置的 `consumers`。HTTP 类路由最多绑定一个插件，AI 路由始终需要内置业务鉴权。发布前由运维人员在专用目录安装并启动插件，设置 `GATEPINE_PLUGIN_DIR`。预览和发布校验绑定，不调用插件。移除字段或置为 `null` 即解除绑定，请先确认替代鉴权生效。

| 字段 | 约束 |
|---|---|
| `id` | 1 至 32 个 ASCII 字母、数字、短横线或下划线。只填插件名，网关在专用目录查找同名 `.sock` |
| `timeoutMs` | 0 或省略时每次调用限时 500 毫秒，显式设置可为 1 至 5000 毫秒 |
| `credential` | 默认空字符串，与 `none` 均不传凭据。普通 HTTP 路由可设为 `bearer`，仅向插件提供单个业务 Bearer 并从回源请求移除。AI 路由禁止转交 Bearer |
| `report` | 默认 `false`。开启时授权前先预留名额，准入后在 HTTP 终态报告一次。名额不足时拒绝新请求 |

授权只发生在内置策略放行之后、执行路由动作之前。插件拒绝、通信失败或容量不足时不回源。完成通知可能重复或丢失，不构成可靠的扣费凭据。部署、升级、停用和恢复要求见[本机插件运维](../04-modules/04-extensions.md)。

### 8、随配置发布只读 JSON 聚合

在同一份 `config` 中配置服务许可、业务鉴权和 `action=aggregate` 路由。读取、预览与试算使用 `config:read`，发布和回滚使用 `config:write`。聚合路径许可不改变管理权限。实际 GET 访问业务监听器，使用该路由要求的业务凭据。

| 快照字段 | 写入和读取约定 |
|---|---|
| `services[].aggregatePaths` | 最多 16 条不同的精确路径，默认空数组，空时响应省略。启用后须使用固定单播 IP 的 HTTP(S) 服务，禁止重试、保留入站主机名、配置 `hostHeader` 及启用 LLM 统计 |
| `routes[].aggregate` | 仅聚合动作必填，禁止显式 `null`。路由要求精确主机和路径、`methods=["GET"]`、非空业务认证策略。路由级 `serviceId` 留空 |
| `aggregate.timeoutMs` | 50 至 5000 毫秒，省略取 1000。可选插件有效超时须更短 |
| `aggregate.sources[]` | 2 至 4 个源，按顺序给出 `name`、`serviceId`、`path`，可选 `required` 默认为 `true`，至少一项必需。预览和读取结果会补全 `timeoutMs` 与 `required` |

预览和发布时会检查每个源的服务许可、协议、节点、监听冲突和策略组合。即使地址不同，源端口也不得与管理或任一 TCP 类业务监听端口相同。无效配置返回 422。试算不核对本机管理端口。更改共享服务时，通过 `POST /simulate/compare` 核对各父路由，撤销仍在使用的路径需在同一草案解除引用。

命中聚合路由时，试算的 `aggregate.sources[]` 多出只读字段 `access`，不可写回配置。业务合成结果的结构见[接口定义](./openapi.yaml)中的 `AggregateResult`。准入拒绝、完整与部分结果、必需源失败和回退步骤见[只读 JSON 接口聚合](../03-config/07-aggregate.md)。

## 四、查询历史和恢复配置

### 1、恢复指定版本

`GET /revisions` 按版本降序返回最近 100 个发布记录。`GET /revisions/{revision}` 只返回版本号和配置。版本 0 始终表示初始空配置，历史列表中没有该项。请求已超出保留范围的版本返回 `422`。

恢复前可取回目标配置，以当前版本为基线预览。假设目前版本为 8，下面的 `POST /rollback` 请求会把版本 7 的配置重新发布为版本 9。`reason` 与发布时规则相同，去除首尾空白后须为 1 至 300 个 Unicode 码点。服务端添加的恢复版本前缀不占用字数。历史版本只保存文件引用，恢复时所需目录和证书仍须可用。

```json
{"baseRevision":8,"revision":7,"reason":"恢复上一版入口","operationId":"c413bc2a77260d141288cc6f509a3b51"}
```

### 2、核对断线前的提交结果

`POST /publish` 和 `POST /rollback` 均可在 JSON 中附加 `operationId`。每次新操作生成 16 个随机字节，编码为 32 位小写十六进制字符串，例如在 Python 中调用 `secrets.token_hex(16)`。不要复用示例值或填入凭据。显式传 `null`、格式不符或在 `POST /preview` 附加该字段均返回 `422`。同一操作者在记录保留期内重复使用同一标识会收到 `409`，即使后来更换了基线或从发布改为回滚。

若上述请求丢失响应，用原账号的可写会话或发起请求的同一把可写访问密钥调用 `GET /operations/c413bc2a77260d141288cc6f509a3b51`。例如 `{"status":"superseded","revision":9,"currentRevision":10}` 表示恢复已提交，但生效版本已前进到 10。查询成功返回 `200`，包含 `status` 和 `currentRevision`，不返回配置和原因。只有已提交的两种状态带操作产生的 `revision`。

| `status` | 判断与下一步 |
|---|---|
| `pending` | 正在处理。稍后用同一标识再次查询 |
| `applied` | 已提交，仍是当前版本。读取配置和就绪状态，核实实际业务入口 |
| `superseded` | 已提交，其后还有其他发布。保留草案，比较当前配置与该操作的版本 |
| `failed` | 已确认操作失败。查明原因，重新预览，新的提交使用新标识 |
| `unknown` | 暂时无法确认。保留草案，核对就绪状态、配置、历史和审计，不能据此认定失败或自动重发 |

实例按登记顺序保留最近 5000 条已结束的操作记录。版本与成功记录在同一事务中保存。重启时，已登记但未提交的操作记为 `failed`。请求未到达、登记前已被拒绝、记录已清理、使用其他操作者查询，或目标版本为当前版本但运行快照尚未就绪时，结果均可能为 `unknown`。

未携带操作标识的提交仍可通过 `GET /config` 和 `GET /revisions` 核对。操作标识与响应头 `X-Request-Id` 各自独立，后者只关联单次 HTTP 请求。

## 五、证书、统计与审计

| 接口 | 调用约定 |
|---|---|
| `POST /certificates/import` | 提交 `id`、`certPem` 和 `keyPem`。证书链上限 1 MiB，私钥上限 64 KiB。保存返回的 `id`、`certFile` 和 `keyFile`，将该对象写入 `config.certificates`，由 HTTPS 监听器引用，再预览发布 |
| `GET /certificates` | 只列当前配置引用的证书，每行 `revision` 为读取配置的版本。证书读取失败时返回 `status=unavailable` 和空 `expiresAt`。轮换步骤见[证书轮换](../05-maintenance/03-certificates.md) |
| `GET /metrics` | 返回进程计数、最近 60 个分钟桶、路由统计、最多 100 条近期日志和上游状态。`revision` 是读取资源信息时的配置版本，累计数据可跨版本。`rssBytes` 是进程常驻内存，读取失败或不支持的平台返回 0 |
| `GET /metrics/plugins` | 按插件 ID 查询当前策略引用、在途授权、报告占用和最近结果。只读取内存，不触发插件调用 |
| `GET /metrics/hourly` | 读取可选的跨重启全实例合计。默认最近 24 个 UTC 小时，详见[小时统计](../05-maintenance/12-hourly.md) |
| `GET /metrics/prometheus` | 使用管理凭据拉取 Prometheus 0.0.4 文本，可为采集器签发仅含 `metrics:read` 的 `viewer` 访问密钥 |
| `GET /audit` | 合并配置事件和最近 200 条身份事件，按时间倒序返回最多 300 条。`user.role`、`user.disable`、`user.enable` 分别记录角色变更、停用和启用。变更原因会进入审计，避免填写密钥 |
| `GET /audit/page` | 按筛选条件跨两库查询，返回本页和翻页位置，适用于超过 300 条的检索 |

启用 `GATEPINE_RENEWAL_DIR` 后，证书条目另带 `renewal`。任务状态 `checking`、`not_due`、`unchanged`、`deployed`、`failed` 依次表示检查中、未到续期时间、无需变更、已发布、失败。报告缺失或无效时仅返回 `{"status":"unavailable"}`，不会因此判定证书失效。未配置目录时省略 `renewal`。

有效报告的 `version=1`、`id`、`attemptedAt` 和 `warning` 均会返回。`not_due`、`unchanged`、`deployed` 必须带检查版本 `revision` 与 `lastSuccessAt`，检查版本可能早于当前配置版本。最近成功检查时间可以来自元数据检查，核对实际握手应单独看 `lastVerifiedAt`。`unchanged` 和 `deployed` 必须有这个字段且与 `lastSuccessAt` 相同。循环模式可有 `nextCheckAt`。时间均为 UTC 秒精度，未取得的可选字段省略。失败时用 `errorCode` 定位阶段，具体取值见[接口定义](./openapi.yaml)。

需要重复核对一段历史时用 `GET /admin/v1/audit/page?category=config&limit=20`。首次响应的 `items` 包含事件、`source` 与 `id`，例如 `config:12`。按 UTC 毫秒降序，同毫秒先列配置库、再列身份库，库内按序号降序。每个来源以首次读取时的序号范围为准，两库不共享事务。新写入的事件即使时间较早也不混入已有翻页结果。

| 参数 | 约束 |
|---|---|
| `source`、`category` | 来源为 `config` 或 `identity`。分类 `config` 仅发布，`certificate` 仅证书导入，`user` 为非密钥的身份事件，`key` 为密钥事件，`denied` 为身份库中动作以 `.denied` 结尾的事件 |
| `actor`、`action`、`q` | 前两者精确匹配，分别最多 512、128 个 UTF-8 字节。`q` 在操作者、动作、详情中匹配字面子串，仅 ASCII 忽略大小写，最多 128 个字符。去掉首尾空白，禁止空串和控制字符。使用查询串编码，不填写任何凭据 |
| `from`、`until` | RFC 3339 时间，带时区，最多三位秒小数。含起点、不含终点，同时提供时起点须更早 |
| `limit`、`cursor` | 每页 1 至 100 条，默认 50。首次不带游标，重访使用响应的 `cursor`，下一页使用 `nextCursor`，末页为 `null` |

条件取交集，未选参数省略，拒绝重复与未知参数。每页重新鉴权，继续检索时沿用原管理凭据、条件和每页条数。重新登录后原会话位置失效。原地轮换管理密钥时保留密钥身份，权限未变的新值可继续翻页，旧值失效。首屏起最多 10 分钟有效，实例最多保留 1024 个位置。值不合法返回 422，位置失效、筛选条件变化、历史裁剪或实例重启后原游标返回 409，此时从第一页重新查询。每次最多并行两次审计分页读取，繁忙时返回 503，客户端可稍后重试。界面与筛选示例见[审计检索](../11-hosts/10-audit.md)。

## 六、区分业务并发与请求统计

`GET /metrics` 的 `connections.active` 计算业务入口占用的 TCP 连接及 UDP 会话名额，管理端口单独监听。顶层 `active` 计算处理中 HTTP 请求和四层会话。HTTP 长连接可以处于空闲状态，HTTP/2 在一条连接上也可以并发多个请求。判断并发余量时使用 `connections.limit` 和 `connections.active`。

- 实例总上限由启动参数 `--max-connections` 或 `GATEPINE_MAX_CONNECTIONS` 设置，范围为 1 至 1,000,000，默认 8192。修改后重启进程生效。
- 单监听上限通过 `config.listeners[].maxConnections` 随配置发布，范围为 0 至 1,000,000。省略或填 0 时，TCP 类入口遵循实例总上限，UDP 每个监听默认最多 1024 个会话。两个上限同时生效，降低上限只限制新连接或新会话。
- 达到上限后新 TCP 连接被关闭，新 UDP 会话的数据报被丢弃。统计可能记录状态 503，客户端未必收到 HTTP 响应。

进程重启后内存计数重新开始。除 HTTP 请求外，四层会话结束及限流丢弃等事件也进入 `requests`。`errors` 计入记录状态码大于等于 400 的事件和失败的原生 gRPC 调用。同一次调用即使符合两个条件也只加一。`statusCodes.success` 仍是 2xx 数量，可能包含 RPC 失败。

| 字段 | 统计口径 |
|---|---|
| `rps` | 最近已结束且完整覆盖的 UTC 自然分钟内事件数除以 60。窗口不足时按启动以来事件数和实际运行秒数折算 |
| `statusCodes`、`protocols` | 按 2xx、3xx、4xx、5xx 和其他状态码分组。按来源协议区分 `TCP`、`UDP`、`TLS`、`HTTP`。HTTPS 终止后的请求和与四层协议同名的 HTTP 扩展方法均归为 `HTTP` |
| `bytesIn`、`bytesOut` | 从业务入口看入站和出站。总量及 `series[]` 按传输进度递增。请求数、错误和耗时按结束分钟归属，同一长流可能在多个分钟内有流量、只在最后一分钟有请求数 |
| `avgMs`、`p50Ms`、`p90Ms`、`p95Ms`、`p99Ms` | 从启动至今全部已记录事件的平均耗时和直方图估算分位值，单位毫秒。`series[].p95Ms` 仅对应该 UTC 分钟 |
| `latencyBuckets` | `leMs` 为包含在内的区间上界，末桶为 `null`。`count` 是各区间独立计数。Prometheus 的耗时桶改用秒，按上界累计 |
| `cpuPercent` | 相邻进程采样的 CPU 使用率，100 表示占满一个核心，多核时可超过 100。首次或无法采样时为 `null`，间隔不足 100 毫秒时复用上次结果 |

### 1、按服务和接口统计

`GET /metrics` 总是返回 `services` 和 `apis` 数组。两者均按累计事件数降序排列，每项带 `requests`、`errors`、`bytesIn`、`bytesOut` 和 `p95Ms`，分位值按合并后的耗时分布估算。聚合维度不保存请求路径或查询参数。

`logs[].revision` 记录请求或四层会话使用的配置版本。流量跨越发布时仍归入原版本。未知版本用 0 表示。`logs[].service` 给出实际选择的服务 ID，普通代理因服务来源规则被拒绝时记录拒绝它的服务，未选服务时为空字符串。读取旧版响应时兼容字段缺省或四层版本为 0。

| 字段 | 分组与边界 |
|---|---|
| `services` | 按事件发生时选定的服务 `id` 分组，覆盖各协议。路由改指其他服务后，旧计数仍归原服务。最多保留 1024 个服务 ID，后续新 ID 合并为 `<other>` |
| `apis` | 按 HTTP 路由 ID `route` 与方法 `method` 分组。命中的静态路由或被拒绝的请求也可计入，未匹配和四层流量不计入。最多保留 2048 个组合，后续新组合汇入 `route=<other>`、`method=*` |

`logs[].canary` 仅在配置灰度且已进入服务选择时返回。值为 `true` 时，记录对应灰度服务。值为 `false` 时，记录对应主服务，包括主服务拒绝来源的情况。`logs[].requestId` 仅在命中已开启关联标识的路由后返回。以上字段反映请求当时的配置。

HTTP 记录可读取 `logs[].reason`。四层事件可以省略该字段。排查同为 `503` 的请求时，先区分服务并发占满、没有健康节点还是后端主动返回，再关联当时的服务和配置版本。

| `reason` | 处理结果 |
|---|---|
| `upstream` | 普通代理取得上游响应，包括上游返回的 `4xx` 和 `5xx` |
| `service_busy`、`no_healthy` | 服务在途名额已满、没有可用回源节点 |
| `upstream_timeout`、`upstream_error` | 等待响应头超时、回源交换失败 |
| `idle_timeout`、`stream_error`、`cancelled` | 等待正文空闲超时、流处理出错或取消。客户端可能已收到响应头，结束记录可分别为 `504`、`502`、`499`。AI 非流式响应在完成 JSON 解析前空闲超时可记录 `502 idle_timeout` |
| `invalid_request`、`invalid_source`、`unmatched` | 请求不符合要求、可信代理来源链无效、没有匹配路由 |
| `forbidden`、`policy`、`body_limit`、`preflight` | 服务来源拒绝、策略返回、请求体超限、跨域预检响应 |
| `plugin_denied`、`plugin_unavailable` | 插件拒绝或授权参数无效、插件已撤下、故障或容量已满。结合 `plugins` 计数判断原因 |
| `static`、`redirect`、`ai` | 静态资源、重定向或 AI 路由处理。结合状态码判断是否成功 |
| `aggregate`、`aggregate_partial` | 聚合完整或部分成功，两者都返回 200 |
| `aggregate_failed`、`aggregate_busy`、`aggregate_timeout` | 聚合失败、实例名额已满或聚合超时。结合父响应的 `errors` 判断具体来源和分类 |
| `internal`、`shutdown` | 内部处理失败、服务停机 |
| `udp_queue_full`、`udp_session_limit`、`udp_receive_error` | UDP 入站队列或载荷预算已满、会话名额不足、接收失败 |
| `udp_reply_budget`、`udp_reply_timeout` | UDP 回包等待时载荷预算不足或超时，详见 [UDP 会话](../04-modules/07-udp.md) |

### 2、区分服务容量与调用方额度

`GET /metrics` 始终返回 `serviceLimits` 和 `consumers` 数组，未启用相关配置时为空。两者均只反映当前进程，跨版本客户端应兼容旧版省略字段。

- `serviceLimits[]` 仅列出启用以下任一项的 HTTP、HTTPS 或 h2c 服务，按 `service` 对应服务 ID。相同 ID 的普通转发、AI 回源与聚合子请求共享限制。健康探测不占用名额，单次回源内部重试不另占名额。
- `services[].maxInFlight` 为 0 至 1,000,000，默认 0 关闭。达到上限时立即拒绝新回源并返回 `503`，不等待队列，也不把节点标为故障。名额持续至上游正文结束、取消或升级后的 WebSocket 连接结束。原生 gRPC 的本地并发拒绝在客户端表现为 `UNAVAILABLE`，日志仍保留 503 和 `service_busy`。
- `services[].responseIdleMs` 为 0 至 86,400,000 毫秒，默认 0 关闭。收到响应头后，仅在等待下一段上游正文时计时，收到数据后重新计时。下游背压和升级后的 WebSocket 不使用该定时器。超时不重放请求，不改写已发出的响应头，不作为健康检查失败。
- 每行带有上述两个阈值、当前占用 `inFlight`、累计并发拒绝数 `rejected` 和累计正文超时数 `idleTimeouts`。同 ID 调额或变更地址保留状态。两项均关闭时不追溯这段时间内新接入的流。移除服务后再添加会重新计数。
- `health[]` 按 `service` 和 `endpoint` 给出节点状态。`healthy` 表示当前未被健康规则摘除，`drain` 是独立的人工维护标记。`healthy=true` 且 `drain=false` 才可能接收新请求，实际选择还看主备与权重。节点 `inFlight` 包含连接尝试、在途请求和已有会话，不含空闲连接和主动探活。它不依赖是否开启服务并发保护。
- `consumers[]` 以 `policy` 和 `consumer` 标识调用方。读取当前阈值 `rpm`、`maxConcurrency`、`tpm`，对照活动请求 `active`、本窗口准入数 `windowRequests`、本窗口已知 AI 用量 `windowTokens` 和跨窗口上报次数 `lateUsage`。累计准入为 `requests`，累计额度拒绝 `rejected` 包含并发拒绝 `concurrencyRejected`、TPM 拒绝 `tokenRejected` 和 RPM 拒绝。鉴权失败不计入这组数字。

### 3、判断回源池是否频繁淘汰

`GET /metrics` 的 `upstreamPools` 汇总 HTTP 类回源连接池。池键包含 I/O 运行时、目的地址和协议等信息。同一目的地可对应多个池，多个服务也可能复用同一池。以下八个字段均为非负整数。

| 字段 | 统计口径 |
|---|---|
| `capacity`、`registered` | 注册表默认容量为 256 个池键，`GATEPINE_POOL_KEYS` 可设置 1 至 1024。后者为当前登记的键数。每个池可容纳多条连接 |
| `reactors` | 当前登记的键涉及的独立 I/O 运行时数。仅统计当前有池的运行时 |
| `created`、`evicted` | 进程启动以来注册池键的次数，以及因容量限制淘汰池键的次数。同一键被淘汰后再注册会增加 `created`。保留原键的 DNS 地址换代只替换传输对象，不增加这两项 |
| `idleLimit` | 每池基础空闲上限，默认 32。显式设置 `GATEPINE_POOL_IDLE` 时，按指定的 1 至 256 执行固定上限 |
| `reserveCapacity`、`reserveInUse` | 明文 HTTP/1.1 各池共享的空闲连接余量上限和当前借用数。默认全实例共享 256 个名额，显式设置 `GATEPINE_POOL_IDLE` 后两项均为 0 |

在相同负载下对比两次采样。若 `registered` 接近容量且 `created` 和 `evicted` 持续增加，结合目的地址、运行时分布、上游新建连接数和 P99 排查。单看池数不能判断活动套接字或文件描述符数量。

### 4、读取推理服务统计

普通代理仅在上游服务设置 `llm=true` 时采集推理统计，支持 `http`、`https`、`h2c`，默认关闭。AI 路由自动观察实际选中服务返回的推理响应。模型列表由网关本地生成，不计入推理统计。开始观察首条 SSE 或结束首次非流式请求前，`GET /metrics` 省略 `llm`。有记录时 `llm` 返回进程累计值，`llm.services` 按服务 `id` 拆分，最多保留 256 个服务 ID，其余汇入 `<other>`。

除请求数、错误数和进出字节数外，整体与服务项共用以下字段。

| 字段 | 解释 |
|---|---|
| `inputTokens`、`outputTokens`、`usageSamples` | 前两项为上游报告的输入与输出用量总和。仅统计成功响应中能读取到完整用量的样本。`usageSamples=0` 表示缺少可用样本，不能据此判定消耗为零 |
| `usageUnknown`、`usageCoverage` | 缺少完整用量的已结束请求数及已知用量占比。后者为 `usageSamples / requests`，范围 0 至 1，无终态时为 `null` |
| `activeStreams`、`peakStreams` | 收到 SSE 响应头后的当前活跃流数量与并发峰值。全局峰值独立统计，不累加各服务峰值 |
| `streams` | 已结束的 SSE 数，等于 `completedStreams`、`cancelledStreams`、`failedStreams` 之和。正常传输完毕的 2xx 即为完成，未结束即取消单列，其余归为失败 |
| `firstByteMs` | 有数据帧的请求从开始到首个非空响应数据帧的平均毫秒数，无样本时为 `null`。数据帧可能只含元数据，因此此值不能用作首个模型令牌耗时 |
| `firstContentSamples`、`firstContentMs` | AI 流式协议转换中首次有效正文或工具参数增量的样本数和平均耗时。普通透传、心跳和角色声明不计入。已观察到增量后中断仍保留此样本 |
| `firstContentP50Ms`、`firstContentP95Ms` | 同一组首次有效输出样本的估算分位值。单位为毫秒，无样本返回 `null` |
| `durationP50Ms`、`durationP95Ms` | 所有已结束推理请求总时长的估算分位值，含非流式、失败及取消。单位为毫秒，无样本返回 `null` |

被动观察仅解析未压缩的 `application/json`、`application/*+json` 和 SSE 响应。单个 JSON 或 SSE 事件的观察上限为 64 KiB，整个 SSE 流的观察上限为 8 MiB，最多同时观察 128 个响应。压缩、超限或没有空余观察名额时，仍可累计请求数、字节数等基础统计。只有状态为 2xx 且具备完整用量时才纳入样本，同一响应采用最后一次有效累计值。

AI 路由的非流式适配器已解析 JSON 时可直接提交输入和输出用量，大向量响应也能纳入样本。AI 路由的流式适配器在成功结束时提交最后一对完整数字，不需要再次解析或占用被动观察名额。中断、错误或缺少用量时不补算。采样及分位数边界见[流式观测](../04-modules/06-llm-metrics.md)。

### 5、核对 AI 部署统计

已配置部署时，具备 `metrics:read` 的访问密钥或登录会话可从 `GET /metrics` 读取 `ai.targets`。按 `id` 与当前快照中的 `aiTargets` 关联，查询别名、路由和服务。未配置部署时省略 `ai`。读取部署配置另需 `config:read`。

| 字段 | 含义 |
|---|---|
| `requests`、`errors` | 按部署尝试计数，以非 2xx 结束的尝试计入错误。未发出请求就遇到本地服务并发满或无可用节点时，不消耗部署请求额度，仍保留调用方计数。跨部署重试会计为多次尝试 |
| `active` | 当前占用的部署并发名额，含流式传输 |
| `limited` | 当前部署因并发上限、每分钟额度或冷却拒绝尝试的次数。触发全局 AI 限制时尚未选部署，不计入此项 |
| `quotaLimited` | 因 RPM 或 TPM 达限拒绝的累计次数，包含在 `limited` 中 |
| `limitedReasons` | 按部署选择时首次命中的 `rpm`、`tpm`、`concurrency`、`cooldown` 归类，四项合计等于 `limited` |
| `serviceBusy`、`noHealthy` | 服务已满、无可选节点的次数。请求未发出时退回本次部署额度，不计入部署尝试数 |
| `cancelled` | 在途尝试被取消的次数，已计入 `errors`。上游返回 HTTP 499 不记为本地取消 |
| `windowRequests`、`windowTokens` | 当前固定窗口内准入的请求数及同窗口成功上报的输入与输出 Token 总数 |
| `windowExcessTokens`、`usageLate` | 前者为当前窗口已知用量超出 TPM 的部分，未启用软限额或窗口已结束时为 0。后者是已知用量在准入窗口结束后才上报的累计次数 |
| `windowRemainingSeconds` | 当前窗口剩余秒数，向上取整。窗口未开始或已过期时，三个窗口字段均为 0 |
| `cooldownSeconds` | 剩余冷却秒数，向上取整。上游返回 `429` 或 `503` 时采用单个 `Retry-After` 十进制秒值，最少 1 秒、最多 300 秒。缺失、重复、日期或无效值按 10 秒处理。已有更长冷却时保留原截止时间 |
| `inputTokens`、`outputTokens`、`usageSamples` | 按部署累计的输入、输出用量及有效样本数，与 `llm.services` 是同一批响应的不同汇总维度，不能累加作为账单 |
| `usageUnknown`、`usageMissing` | 所有已结束但缺少完整用量的尝试数，以及其中以 2xx 结束的次数。两项均不含明确上报的零用量 |
| `usageCoverage` | `usageSamples` 除以已结束的尝试数 `requests - active`，范围 0 至 1，分母为 0 时返回 `null` |

相同部署 ID 下，调整能力、权重、优先级、别名或限额时保留当前计数和冷却状态。变更 `provider`、`serviceId`、`model`、`basePath` 或 `keyEnv` 时重新累计。移除部署后当前统计中不再返回该行。

`ai.recent[]` 最多保留 64 条开启 `requestId` 且产生部署决策的记录，最新在前。每条含 `requestId`、`route`、`revision`、`events` 和省略次数 `omitted`。事件按顺序列出最多 5 次跳过和 3 次尝试，含部署 `id`、`reason`、可选的 `status` 和 `cooldownSeconds`。上游响应头不代表长流最终结果，请按请求 ID 关联 `logs`。各原因见[部署决策记录](../03-config/04-ai-capabilities.md)。

### 6、检查插件授权与完成报告

只有启用插件目录时 `GET /metrics` 才返回 `plugins`。这里和 Prometheus 都只提供进程合计，重启后重新累计。报告投递失败不改变授权结果。

| 字段 | 如何处理 |
|---|---|
| `inFlight`、`concurrencyLimit` | 同时进行的授权数及上限 64。请求正文传输不占授权名额 |
| `allowed`、`denied` | 授权通过、拒绝次数。拒绝含业务 Bearer 缺失或格式异常等本地错误 |
| `busy`、`unavailable` | 前者检查授权并发和报告名额，后者检查换版记录、插件进程、套接字、超时与协议。两类均导致新授权返回 503 |
| `reportPending`、`reportCapacity` | 已预留、排队中及投递中的报告数与上限 256。长流结束前可能持续占用预留名额 |
| `reportAcknowledged`、`reportFailed`、`reportRetries` | 已确认、放弃投递的事件数及额外尝试次数。报告未能送达时核对插件侧持久记录，不能从计数推断所有报告均已完成结算 |

按插件排查时调用 `GET /admin/v1/metrics/plugins`，无需查询参数或请求体。所有登录角色和有 `metrics:read` 的访问密钥均可读取。凭据无效时返回 401，权限不足时返回 403。成功时返回 200，顶层固定包含下表五个字段。接口不列出插件目录、套接字路径、策略名、路由、请求标识、凭据或原始错误，也不探测插件。

| 字段 | 口径 |
|---|---|
| `enabled` | 是否启用插件目录。关闭时 `rows=[]`、`evictions=0`。开启但既无引用也无样本时同样返回空数组 |
| `revision` | 查询策略所用的快照版本，不含草案。用于核对引用，无法限定计数的起点 |
| `capacity` | 固定为 512，仅限制进程内保留样本的插件 ID 数。授权和报告名额仍由所有插件共享 |
| `evictions` | 本进程累计淘汰的空闲样本数。样本满时新 ID 可替换空闲项，授权或报告名额仍在使用的项保留 |
| `rows` | 已就绪快照的策略引用与保留样本按 ID 合并去重，区分大小写，按 ASCII 升序，最多 4096 个配置引用加 512 个样本，共 4608 行 |

每行的 `id` 为插件标识。`configured=true` 表示当前快照已就绪且至少有一条策略引用它，包括未挂到任何路由的策略。核对线上引用时，另查同一实例、同一版本的 `GET /metrics`，确认 `ready=true`。未就绪时只列出保留样本，`configured` 均为 `false`。恢复失败或关闭插件目录时，空列表不能说明已保存的引用全部移除。

`sampled=true` 表示内存中有该 ID 的记录，可能只发生过尚未完成或已取消的授权。没有样本时各计数和占用为零，最近结果和时间均为 `null`。既无引用又无样本的 ID 不出现。

每行包含 `GET /metrics` 中 `plugins` 的九个计数和占用字段，不重复返回 `concurrencyLimit`、`reportCapacity`。同一 ID 跨策略和版本合并，样本被淘汰或进程重启后重新累计，逐行相加可能与进程合计不同。`inFlight` 与 `reportPending` 可同时包含同一请求。授权完成前取消不会增加授权结果数。

| 最近结果字段 | 如何判读 |
|---|---|
| `lastAuthorization` | `allowed` 放行，`denied` 插件业务拒绝，`rejected` 本机方法名或业务凭据校验失败。后两种均累计到 `denied` |
| 同一字段的故障和容量结果 | `busy` 表示授权或报告名额已满。`offline` 表示连接时套接字不存在或拒绝连接，`unavailable` 表示其他不可用。后两种均累计到 `unavailable` |
| `lastReport` | `acknowledged` 收到确认，`failed` 结束投递仍未确认。单次重试不产生新终态 |
| `lastAuthorizationAt`、`lastReportAt` | 各自结果的记录时间，RFC 3339 UTC 毫秒。尚无对应结果时该结果与时间同时为 `null`，四个字段始终存在 |

两种最近结果可能来自不同请求。一次放行无法证明插件仍然在线。撤下某 ID 的最后一条策略引用后，尚未登记授权的旧请求返回 503，即便随后恢复同一 ID 也不会调用插件。这类请求计入全局 `unavailable`，只更新已存在的 ID 样本。已登记的授权和报告仍使用原绑定。切换示例见[接口定义](./openapi.yaml)的 `pluginMetrics`，停旧进程前按[插件运维步骤](../04-modules/04-extensions.md)复核旧流和报告。

### 7、读取 HTTP 延迟与会话时长

监控客户端升级时先检查 `http` 是否存在。新接口始终返回 `http`、`sessions`、`grpc`，分钟行新增 `httpSamples` 和 `httpP95Ms`。连接旧实例时如需沿用顶层耗时，请将其标为全部事件，避免与纯 HTTP 指标拼成同一条曲线。当前接口的统计窗口均从本次进程启动开始，分钟序列保留最近 60 个 UTC 自然分钟。

| 统计对象 | 字段与样本 |
|---|---|
| `http` | `samples` 为已结束 HTTP 请求数。`avgMs` 为这些请求的平均耗时，`p50Ms`、`p90Ms`、`p95Ms`、`p99Ms` 为估算分位值。`latencyBuckets` 结构同顶层，独立桶的计数总和为 `samples` |
| `series[]` | `httpSamples` 为本分钟结束的 HTTP 请求数。`httpP95Ms` 只计算这些请求。`p95Ms` 继续覆盖全部事件 |
| `sessions[]` | 按 `protocol` 查找 `TCP`、`TLS`、`UDP`、`WebSocket` 四行。`active` 为当前会话数，`completed` 为累计结束数，含异常结束。`avgMs`、`p95Ms` 仅使用各自已结束的会话 |

没有样本时平均值与分位值均为 0。绘图时先检查样本数，空分钟留空。HTTP 耗时包含 SSE 和 gRPC 在内的完整请求生命周期。WebSocket 只将握手计入 HTTP，升级成功后的隧道独立计时。顶层 `active` 不单列隧道，连接槽位看 `connections.active`。四层连接限额与 UDP 局部丢弃不产生 HTTP 或会话时长样本。

`routes`、`services` 和 `apis` 在事件结束时取得完整字节，WebSocket 隧道释放时另向原握手对象追加隧道字节。升级不会增加第二条日志或第二次请求。若全双工请求的上传在响应之后结束，上传释放时再向原路由、服务和接口补记差额，不新增请求、不追改已发出的插件通知。存在在途长流时，对象累计流量可落后于顶层。按协议的计量位置见[业务流量处理](../04-modules/01-data-plane.md)。

### 8、判读原生 gRPC 完成结果

`grpc.requests` 和 `grpc.errors` 分别统计已结束及失败的原生 gRPC 调用。它们已包含在所属 HTTP 请求与网关事件中。`grpc.statuses[]` 每行给出 `status` 和 `requests`，只列出现过的状态。无流量时返回空数组。按相同的字符串值关联 `logs[].grpcStatus`，非原生 gRPC 记录省略该字段。

| `grpcStatus` | 解释 |
|---|---|
| `"0"` 至 `"16"` | 从仅含终态的响应头或尾部元数据取得的 [gRPC 状态码](https://grpc.io/docs/guides/status-codes/)。记录状态 `status=200` 且 `grpcStatus="0"` 才算成功 |
| `missing` | 没有取得终态。结合 `status` 和 `reason` 判断是否发生本地拒绝、响应超时或流中断 |
| `invalid` | 状态重复、位置异常、前导零、越界或非法字符。指标不返回原始异常值 |
| `cancelled` | 响应结束前传输被取消。上游显式给出的业务取消仍记为字符串 `"1"` |

例如上游返回 200 和 `grpc-status: 14` 时，`statusCodes.success`、`grpc.errors` 和 `errors` 各加一。网关本地服务满载返回 `UNAVAILABLE` 时，日志为 `503`、`service_busy`、`"14"`，错误仍只计一次。按状态码分布推算错误率会漏掉前一种失败，直接使用 `grpc.errors / grpc.requests`，分母为零时留空。`grpcStatus` 仅用于观测，原有请求日志和插件的 `status` 语义不变。

### 9、迁移 Prometheus 采集

`GET /metrics/prometheus` 与 JSON 使用相同管理权限。[运行时指标表](../05-maintenance/13-prometheus.md)列出服务保护、节点、插件和回源池的单位、标签与省略数量。节点序号只在同版配置内解释。以下直方图遵循 [Prometheus 文本格式](https://prometheus.io/docs/instrumenting/exposition_formats/)，单位秒，`_bucket` 按 `le` 递增累加，`le="+Inf"` 与 `_count` 相同。不要把各桶相加。全量计数器在重启后重置。

| 指标 | 用途 |
|---|---|
| `gatepine_request_duration_seconds` | 原有全部事件直方图，升级后继续保留 |
| `gatepine_http_request_duration_seconds` | 独立 HTTP 请求耗时直方图 |
| `gatepine_session_duration_seconds` | 按 `protocol` 区分已结束会话的耗时直方图 |
| `gatepine_sessions_active` | 每种 `protocol` 当前活跃会话数 |
| `gatepine_grpc_requests_total` | 按 `status` 分组的原生 gRPC 调用计数，导出全部 20 个固定状态。JSON 的 `grpc.statuses[]` 只列非零行。HTTP 状态需另行核对 |

HTTP 和全部事件的最高有限桶为 120 秒。会话直方图另有 180、300、600、900、1800、3600、7200、21600、43200、86400、604800 秒上界。超过最大有限上界时，JSON 的溢出桶分位值取该组观测最大耗时，[Prometheus 分位数函数](https://prometheus.io/docs/prometheus/latest/querying/functions/#histogram_quantile)对最高无穷桶返回前一桶上界。数分钟的 SSE 响应可能集中落入 HTTP 溢出桶，应结合原始请求记录与溢出样本量判断。

迁移步骤与隔离复核见[日常运维](../05-maintenance/01-operations.md)。访问日志的请求 ID、原始 URL、gRPC 消息和元数据均不作为导出标签。

### 10、查询本机小时合计

`GET /admin/v1/metrics/hourly?hours=24` 接受一个可省略的 `hours` 整数。默认 24，范围 1 至 744，未知、重复、非整数或越界参数返回 422。鉴权与 `GET /metrics` 相同。关闭时接口仍可用。读取只访问内存中的历史快照，不触发写盘或补采。

`GET /metrics` 仅在启用时增加 `hourly` 状态对象。独立接口直接在顶层返回相同字段及 `series` 数组，不嵌套 `hourly`。

| 状态字段 | 含义 |
|---|---|
| `enabled`、`retentionHours` | 是否启用及配置的保留小时数，关闭时为 `false` 和 0 |
| `status` | `disabled` 已关闭，`starting` 初始化中，`ready` 已有可用快照，`degraded` 维护失败。降级时仍可返回 HTTP 200 和最近成功的快照 |
| `updatedAt` | 本进程最近一次成功加载或提交的 UTC 时间，RFC 3339 毫秒精度，尚未成功为 `null` |
| `writeFailures`、`droppedMinutes`、`clockSkews` | 本进程累计的历史维护失败次数、放弃的分钟数和检测到的时钟异常次数。启动加载失败也计入失败，正常滚动不增加丢弃数，重启后计数清零 |

关闭或 `updatedAt=null` 时，`series=[]`。有成功快照时，按请求时刻对应的 UTC 自然小时向前取 `min(hours, retentionHours)` 项，含当前小时，按时间升序。实时接口的 `series` 每项是一分钟，历史接口的 `series` 每项是一小时，两者不可直接拼接。

| 每小时字段 | 含义 |
|---|---|
| `time` | UTC 小时起点，区间含起点、不含下一小时起点 |
| `state` | `missing` 未观察，`partial` 有样本但未完整覆盖，`complete` 覆盖 60 个完整分钟 |
| `observedMinutes`、`completeMinutes` | 两者均为 0 至 60。观察数含部分分钟，完整数不大于观察数。进程在同一分钟内多次重启，按同一覆盖分钟计 |
| `summary` | 缺口为 `null`。其余小时即使没有业务流量也返回合计对象 |

合计的 `requests`、`errors`、`bytesIn`、`bytesOut` 沿用实时统计的事件与传输口径，在观察到的分钟内累加。`httpSamples` 是已结束 HTTP 请求数。`httpAvgMs`、`httpP95Ms` 和 `httpP99Ms` 分别为 HTTP 平均耗时与合并直方图后的分位估计，单位毫秒。没有 HTTP 样本时三项均为 `null`，适用于只有四层流量的小时。实时统计另有独立的空值约定。

### 11、判断聚合请求是否完整

`GET /metrics` 沿用 `metrics:read` 权限。当前配置有聚合路由，或本进程曾实际尝试聚合时，顶层返回 `aggregate`。以下字段均为非负整数，跨路由、工作线程和配置版本共享，进程重启后重新累计。

| 字段 | 含义 |
|---|---|
| `limit`、`inUse` | 实例聚合上限 16 和当前占用。结果交给 HTTP 层后，仍持有响应数据时名额可能尚未释放 |
| `complete`、`partial` | 全部成功和仅可选源失败的次数。判断有无缺项需要单独查看 `partial` |
| `failed`、`rejected` | 必需源或网关整体失败次数。实例名额已满时两项都增加，`rejected` 已包含在 `failed` 内 |
| `cancelled` | 聚合开始后，交给 HTTP 层前取消的次数 |
| `sources` | 已完成及超时子请求的分类计数，字段固定为 `ok`、`timeout`、`busy`、`unavailable`、`upstream`、`invalid_json` 和 `too_large`。父请求取消时，未完成的源不补记错误 |

从通过前置检查和授权、尝试领取聚合名额开始，每次父请求只记一个终态。预检和前置拒绝不增加这些计数。聚合只写一条父请求日志，`service` 与 `upstream` 为空，出口流量只计实际发送的父响应字节。交给 HTTP 层后客户端断开，访问日志可记录 499，已记录的聚合终态保持不变。

## 七、处理错误与验证契约

有请求体的操作使用 `application/json`。本地登录、账号、访问密钥管理和临时站点授权接口上限 8 KiB，配置、试算和导入操作上限 8 MiB。响应带有新生成的 `X-Request-Id`。业务错误通常以 JSON 的 `error` 字段说明原因，客户端应先检查状态和响应类型，再解析正文。

| 状态 | 处理方式 |
|---|---|
| `400`、`413`、`415` | 检查路径参数、JSON 语法、体积和内容类型，框架可能返回纯文本。临时站点接口对无效参数、额外字段和查询参数返回 `400` 与 JSON 错误 |
| `401`、`403` | 分别检查凭据是否有效、角色或初始化条件是否满足。账号、访问密钥和临时站点授权管理要求管理员登录会话。访客查询只接受临时站点凭证。用密钥调用其他接口时检查授权范围。SSO 兑换失败时还需检查一次性凭据、来源及本地账号授权 |
| `404` | 核对接口路径、待删除账号、访问密钥 ID、临时站点授权 ID 和 OIDC 是否已启用 |
| `409` | 核对版本、操作标识是否重复、初始化状态、账号是否重复、本地管理员保护、OIDC 绑定冲突、解绑条件、访问密钥数量或临时站点授权容量 |
| `422` | 检查字段、未知属性、资源引用、端口占用、文件或历史版本。本地登录、账号及访问密钥管理接口的 JSON 提取失败统一返回此状态，其他接口的字段解码失败可能返回文本 |
| `429` | 降低登录或密码操作频率，再退避重试 |
| `500`、`503` | 检查身份服务、数据库与后台任务。`/healthz` 的 `503` 使用空响应体，恢复失败时仍可通过管理端修正配置 |

在已安装 `openapi-spec-validator` 的开发环境，从仓库根目录执行以下检查。第一条检查两份接口定义，第二条检查文档结构与相对链接。跨资源约束、文件可用性和监听冲突仍需在目标实例预览时验证。

```bash
python3 -m openapi_spec_validator docs/10-developer-api/openapi.yaml docs/10-developer-api/ai-openapi.yaml
npm run docs:check:strict
```
