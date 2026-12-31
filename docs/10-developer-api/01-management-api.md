# 管理 API

> **对应代码**
> - `src/admin.rs` — 管理路由、响应、角色检查与就绪探针
> - `src/auth.rs`、`src/auth/login.rs`、`src/auth/accounts.rs` — 登录、凭据及账号管理
> - `src/auth/keys.rs`、`src/auth/usage.rs` — 访问密钥、授权范围和使用统计
> - `src/oidc.rs`、`src/oidc/provider.rs`、`src/oidc/state.rs`、`src/auth/federation.rs` — OIDC 回调、短期凭据与本地账号绑定
> - `src/model.rs`、`src/routing/simulation.rs` — 配置模型与路由试算
> - `src/acl.rs`、`src/policy/validate.rs`、`src/policy/compiled.rs`、`src/policy/cors.rs`、`src/web.rs` — 服务访问限制、请求头与响应头、CORS 和灰度选路
> - `src/runtime.rs`、`src/history.rs` — 预览、发布、版本与审计
> - `src/tls.rs`、`src/metrics.rs`、`src/metrics/dashboard.rs`、`src/metrics/targets.rs` — 证书和统计
> - `src/llm.rs`、`src/llm/usage.rs` — 推理服务的响应与用量统计
> - `src/ai.rs`、`src/ai/validation.rs`、`src/ai/stats.rs` — AI 部署校验、选择与计数
> - `src/main.rs`、`src/stream/udp.rs` — 业务并发参数和 UDP 会话限制
>
> **维护提示** — 调整路径、权限、字段、默认值或错误处理时，连同同目录的 OpenAPI 定义和控制台调用方一起核对
> **最后验证** — 2026-12-31（macOS 下核对两份 OpenAPI 及示例，在隔离调试实例验证灰度试算、配置读取、日志和部署统计。未接入生产身份提供方或商业模型供应商）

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

| 登录会话身份 | 允许的操作 |
|---|---|
| 无管理凭据 | `GET /healthz`、`GET /status`、`POST /bootstrap`、`POST /login` 和三个 `/oidc/` 接口。初始化和单点登录另有来源或凭据要求 |
| 所有登录角色，包括 `viewer` | `GET /me`、`POST /logout`、读取配置和历史、预览、试算、查看证书、审计及统计 |
| `operator` 和 `admin` | 额外允许 `POST /publish`、`POST /rollback` |
| `admin` 登录会话 | 额外允许 `POST /certificates/import` |
| 仅 `admin` 登录会话 | `GET /users`、`PUT /users/{username}`、`DELETE /users/{username}`、`GET /tokens`、`POST /tokens`、`POST /tokens/{id}/rotate`、`DELETE /tokens/{id}` |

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
| `metrics:read` | `viewer` | `GET /metrics`、`GET /metrics/prometheus` |
| `config:read` | `viewer` | `GET /config`、`GET /revisions`、`GET /revisions/{revision}`、`POST /preview`、`POST /simulate`、`GET /certificates` |
| `audit:read` | `viewer` | `GET /audit` |
| `config:write` | `operator` | `POST /publish`、`POST /rollback`。可单独授予，成功响应包含生效的完整配置 |
| `certificates:write` | `admin` | `POST /certificates/import`。启用证书仍须发布配置 |

`operator` 可选 `viewer` 的全部权限，`admin` 可选全部五项。提供 `scopes` 时至少选一项，不得重复或超出角色上限。`kind`、`ttlDays`、`scopes` 均不接受显式 `null`。有效密钥无需额外授权即可调用 `GET /me` 和 `POST /logout`，前者返回的用户名是 `token:<id>`，后者会撤销当前密钥。

**兼容旧调用时注意默认授权。** 只提交 `name` 与 `role` 仍可签发，默认用途 `automation`，有效期 90 天。省略 `scopes` 会授予角色下的全部可用权限。已有旧密钥保留原角色权限，归类为 `automation`。控制台新建表单默认选择 `viewer`、`mcp`、30 天和 `metrics:read`，显式发送所选权限。

| 生命周期 | 行为 |
|---|---|
| 签发 | `POST /tokens` 返回 `id` 与 `token`，实例最多保留 256 个有效密钥。明文仅在签发或轮换当次响应可见，勿写入日志、浏览器本地存储或截图 |
| 查询 | `GET /tokens` 仅列有效密钥，返回 `id`、`name`、`owner`、`role`、`kind`、`scopes`、`createdAt`、`expiresAt`、`lastUsedAt`、`useCount`。未使用时 `lastUsedAt` 为 `null`。计数按成功认证的请求累计，含 `GET /me`，不代表操作成功次数。通常约 5 秒批量写入，查询列表时先刷新。异常退出可能丢失尚未写入的统计 |
| 轮换 | `POST /tokens/{id}/rotate` 无需新参数，控制台确认后发送 `{}`，返回 `id` 和新的 `token`。旧值立即失效，重置使用统计，保留 ID、名称、所有者、角色、权限、用途及原创建和到期时间。审计动作是 `token.rotate` |
| 撤销 | `DELETE /tokens/{id}` 撤销指定密钥。对过期、已撤销或不存在的密钥发起轮换返回 `404` |

## 三、预览、试算和发布

一次发布替换实例的完整配置。先读取 `GET /config` 的 `revision`、`config` 和 `ready`，再复制并修改整个 `config`。**省略的资源集合会变为空数组，提交空对象会清空所有配置资源。** 资源字段和协议组合见[配置说明](../03-config/01-configuration.md)。

1. 将读取到的 `revision` 写入 `baseRevision`，连同候选 `config` 交给 `POST /preview`。响应包含 `changes`、`warnings` 和按模型补全默认字段的 `config`。预览会检查文件、证书和引用，临时预绑定新增或变化的监听端口。预览结束后释放临时端口，Docker 宿主机映射及外部可达性仍需单独验证。
2. 调用 `POST /simulate` 时提交候选 `config` 与 `listenerId`。HTTP(S) 需要 `host`，默认方法为 `GET`，默认路径为 `/`，可附加 `headers` 和 `query`。TLS 透传用 `host` 表示 SNI。试算仅判断路由，无法证明策略放行或上游连通。未命中也返回 `200`，此时 `action` 为 `noMatch`，`routeId` 为空。
3. 核对差异后向 `POST /publish` 提交相同基线、完整候选配置及 `reason`。原因须含非空白字符，最多 300 个字符。服务端再次校验并创建新版本，成功返回 `revision`、`config` 和 `ready`。
4. 收到 `409` 时重新读取当前配置，合并并重新预览。连接中断时发布任务可能仍在执行，先核对 `GET /config` 和 `GET /revisions`，确认结果后再决定是否重试。

[接口定义](./openapi.yaml)中的预览和发布示例假定隔离实例处于版本 0。试算示例将 `app.example.org` 的 `/api/items` 匹配到路由 `api`，目标服务为 `app`，去掉前缀后的路径为 `/items`。可以先单独试算，无需启动示例上游或发布任何配置。

### 1、配置访问限制与跨域规则

以下字段放在 `config` 内的资源对象上。服务、路由和策略可各自填写 `note`，最多 512 个字符，支持中文单行文字，禁止控制字符、行分隔符和段落分隔符。

- `services[].allowIps` 和 `services[].denyIps` 各接受最多 256 个 IPv4、IPv6 地址或 CIDR。以实际连接对端为准，拒绝名单优先，允许名单为空时放行其余来源。前置代理或容器网络可能改变网关看到的来源地址。HTTP 拒绝返回 `403`，四层规则在建立新会话时检查，TCP 和 TLS 拒绝时关闭连接，UDP 拒绝时丢弃数据。
- `policies[].denyIps` 与原有 `allowIps` 用于 HTTP 路由策略，单个名单最多 256 项，同样优先拒绝。代理请求先检查服务来源，再检查路由策略，两层限制都需通过。
- `policies[].corsOrigins` 最多列出 64 个不重复的规范 HTTP(S) 来源，每项最长 512 字节，不含路径、尾斜杠或默认端口。兼容旧字段 `corsOrigin`，二者不能同时非空。`*` 只能单独使用，启用 `corsCredentials` 时须列出具体来源。
- `corsMaxAge` 以秒为单位，范围 0 至 86400。0 表示不发送预检缓存时间。`corsHeaders` 至多列出 64 个预检允许的请求头名称，每项最长 128 字节，忽略大小写去重，禁止 `*`，空列表沿用默认处理。
- 未设置来源时不能启用凭据、填写正数缓存时间或设置非空预检头列表。同一路由绑定多个启用跨域的策略时，来源集合、允许的请求头集合、凭据和预检缓存时间都须一致。

要清除客户端或上游携带的字段，可将下列策略加入 `policies`，再将 `strip-debug` 加入对应路由的 `policyIds`。

```json
{"id":"strip-debug","note":"清除内部调试标记","removeRequestHeaders":["X-Debug-Mode"],"removeResponseHeaders":["X-Powered-By"]}
```

每个删除列表最多 32 个 HTTP 字段名，每个名称最多 128 字节。名称忽略大小写，删除会清除全部同名值。禁止重复，也不能在同一策略同一方向同时设置和删除同名字段。多个策略依照路由绑定顺序生效。受保护字段包括认证、Cookie、来源转发、逐跳头、跨域字段和 `Vary`。删除时额外保护 `Content-Encoding`、`Content-Range`、`Content-Type`、`Grpc-Status`、`Grpc-Message`、`Grpc-Status-Details-Bin`、`Location`、`Cache-Control`、`WWW-Authenticate` 及 `Retry-After`。

### 2、核对路径匹配、改写与灰度分流

HTTP(S) 代理、静态站点和重定向路由可用 `exactPath=true` 让 `pathPrefix` 匹配整个规范化路径。默认仍按分段前缀匹配。精确路径 `/api` 能匹配 `/api?page=2`，不能匹配 `/api/items`。查询条件由 `query` 单独判断。同一站点、相同预检优先级与路径长度下，精确匹配优先于前缀匹配。

`routes[].rewritePrefix` 用于 HTTP(S) 代理路由。启用时 `stripPrefix` 须为 `false`。替换前缀必须是规范绝对路径，最长 16384 字节，根路径以外不能以 `/` 结尾。例如将示例路由的 `stripPrefix` 改为 `false`，设置 `rewritePrefix` 为 `/internal`，`/api/items?page=2` 将转发到 `/internal/items?page=2`。试算的 `path` 只返回 `/internal/items`。

仅 `action=redirect` 可指定非零 `redirectCode`。支持 `301`、`302`、`303`、`307`、`308`，省略或设置 `0` 时实际返回 `307`。`POST /simulate` 命中重定向时，管理接口仍返回 `200`，响应体额外包含实际生效的 `redirectCode`。其余动作和未命中时省略该字段。试算的 `target` 隐去重定向地址中的查询串与片段。将接口定义中的试算请求路径改为 `/old`，可验证 `legacy` 路由返回 `redirectCode=308`、`target=/api/items`。

灰度只适用于 HTTP(S) 的 `proxy` 动作。假设 `web` 已监听 HTTP，`app` 和 `trial` 是两个已存在的 HTTP 类服务，下面的路由让每个匹配请求有 10% 概率选择 `trial`。

```json
{"id":"trial-items","listenerId":"web","host":"app.example.org","pathPrefix":"/api/items","exactPath":true,"action":"proxy","serviceId":"app","canaryServiceId":"trial","canaryPercent":10}
```

- `canaryServiceId` 必须与主服务不同，`canaryPercent` 为 1 至 100 的整数。关闭时同时省略两项，或分别设为空字符串和 0。
- 主服务来源限制始终生效，即使比例为 100%。选中灰度时还要通过灰度服务的来源限制。拒绝时返回 `403`，不会改投另一服务。重试仅限本次选定服务内部的节点。
- `POST /simulate` 不进行随机抽样。命中该路由时，`target` 固定为 `app`，另返回 `canaryServiceId=trial` 和 `canaryPercent=10`。未启用灰度时省略这两项。用近期日志核对每次请求选中的服务，不能用短时间内的样本数推断配置比例。

### 3、随完整配置发布 AI 部署

`config.aiTargets` 是可选部署列表，最多 512 项。没有部署时响应省略此字段，读取方可按空数组处理。更新已有网关时应原样保留未知资源，避免旧版客户端回写配置时移除部署。字段、来源约束和凭据绑定见[接入 AI 网关](../03-config/03-ai-gateway.md)。

1. 在同一份候选快照中加入 HTTP(S) 服务、含 `apiKeyEnv` 的策略、绑定该策略的 `action=ai` 路由和至少一个通过 `routeId` 引用它的部署。部署的 `serviceId` 负责选择服务，路由上的 `serviceId` 留空。预览、试算和读取配置使用 `config:read`，发布与回滚使用 `config:write`。
2. 以[回环示例](../../examples/ai-loopback.json)为 `config`，试算时传入 `listenerId=demo-web`、`host=127.0.0.1`、`method=POST`、`path=/ai/v1/chat/completions`。命中后 `action` 为 `ai`，`routeId` 和 `target` 均为 `demo-ai`，`path` 为 `/v1/chat/completions`。试算不接收推理请求体，也不决定具体部署。
3. 发布后用业务密钥调用模型列表，再发起实际推理。预览会核对引用和配置约束，运行时才检查环境变量中的凭据和供应商地址。管理快照只应包含环境变量名。

`aiTargets[].task` 可限制部署接受的任务。空字符串或省略时支持聊天，`openai` 协议还可处理向量。填入 `chat`、`embeddings` 或 `responses` 后只调度指定任务，后两项仅供 `openai` 使用。`POST /v1/responses` 必须显式指定 `task=responses`。业务请求格式见[模型调用 API](./03-ai-api.md)。

`aiTargets[].tpm` 范围为 0 至 1,000,000,000，默认 0，独立于 `rpm`。两者共用从首个准入请求起算的 60 秒窗口。设置为 0 会关闭对应限制，仍累计窗口数据。成功响应结束并取得完整用量后，网关将输入与输出 Token 之和记入准入窗口。达到或超过上限后，该部署暂停接收新请求。在途请求可继续，跨窗口返回的用量只计入累计值。并发、缺失用量和长流都会影响实际消耗，不能据此保证硬性计费上限。

## 四、查询历史和恢复配置

`GET /revisions` 按版本降序返回最近 100 个发布记录。`GET /revisions/{revision}` 只返回版本号和配置。版本 0 始终表示初始空配置，历史列表中没有该项。请求已超出保留范围的版本返回 `422`。

恢复前可取回目标配置，以当前版本为基线预览。假设目前版本为 8，下面的 `POST /rollback` 请求会把版本 7 的配置重新发布为版本 9。服务端会给原因加上恢复版本前缀，合计长度不得超过 300 个字符。历史版本只保存文件引用，恢复时所需目录和证书仍须可用。

```json
{"baseRevision":8,"revision":7,"reason":"恢复上一版入口"}
```

## 五、证书、统计与审计

| 接口 | 调用约定 |
|---|---|
| `POST /certificates/import` | 提交 `id`、`certPem` 和 `keyPem`。证书链上限 1 MiB，私钥上限 64 KiB。保存返回的 `id`、`certFile` 和 `keyFile`，将该对象写入 `config.certificates`，由 HTTPS 监听器引用，再预览发布 |
| `GET /certificates` | 只列当前配置引用的证书。读取失败的条目返回 `status=unavailable` 和空 `expiresAt`。轮换步骤见[证书轮换](../05-maintenance/03-certificates.md) |
| `GET /metrics` | 返回进程计数、最近 60 个分钟桶、路由统计、最多 100 条近期日志和上游状态。`rssBytes` 是进程常驻内存，读取失败或不支持的平台返回 0 |
| `GET /metrics/prometheus` | 使用管理凭据拉取 Prometheus 0.0.4 文本，可为采集器签发仅含 `metrics:read` 的 `viewer` 访问密钥 |
| `GET /audit` | 合并配置事件和最近 200 条身份事件，按时间倒序返回最多 300 条。`user.role`、`user.disable`、`user.enable` 分别记录角色变更、停用和启用。变更原因会进入审计，避免填写密钥 |

## 六、区分业务并发与请求统计

`GET /metrics` 的 `connections.active` 计算业务入口占用的 TCP 连接及 UDP 会话名额，管理端口单独监听。顶层 `active` 计算处理中 HTTP 请求和四层会话。HTTP 长连接可以处于空闲状态，HTTP/2 在一条连接上也可以并发多个请求。判断并发余量时使用 `connections.limit` 和 `connections.active`。

- 实例总上限由启动参数 `--max-connections` 或 `GATEPINE_MAX_CONNECTIONS` 设置，范围为 1 至 1,000,000，默认 8192。修改后重启进程生效。
- 单监听上限通过 `config.listeners[].maxConnections` 随配置发布，范围为 0 至 1,000,000。省略或填 0 时，TCP 类入口遵循实例总上限，UDP 每个监听默认最多 1024 个会话。两个上限同时生效，降低上限只限制新连接或新会话。
- 达到上限后新 TCP 连接被关闭，新 UDP 会话的数据报被丢弃。统计可能记录状态 503，客户端未必收到 HTTP 响应。

进程重启后内存计数重新开始。除 HTTP 请求外，四层会话结束及限流丢弃等事件也进入 `requests`。`errors` 统计记录状态码大于等于 400 的事件。

| 字段 | 统计口径 |
|---|---|
| `rps` | 最近已结束且完整覆盖的 UTC 自然分钟内事件数除以 60。窗口不足时按启动以来事件数和实际运行秒数折算 |
| `statusCodes`、`protocols` | 按 2xx、3xx、4xx、5xx 和其他状态码分组。事件方法为 `TCP`、`UDP`、`TLS` 时按该名称归类，其余归为 `HTTP`，含 HTTPS 终止后的 HTTP 请求 |
| `avgMs`、`p50Ms`、`p90Ms`、`p95Ms`、`p99Ms` | 从启动至今全部已记录事件的平均耗时和直方图估算分位值，单位毫秒。`series[].p95Ms` 仅对应该 UTC 分钟 |
| `latencyBuckets` | `leMs` 为包含在内的区间上界，末桶为 `null`。`count` 是各区间独立计数。Prometheus 的耗时桶改用秒，按上界累计 |
| `cpuPercent` | 相邻进程采样的 CPU 使用率，100 表示占满一个核心，多核时可超过 100。首次或无法采样时为 `null`，间隔不足 100 毫秒时复用上次结果 |

### 1、按服务和接口统计

`GET /metrics` 总是返回 `services` 和 `apis` 数组。两者均按累计事件数降序排列，每项带 `requests`、`errors`、`bytesIn`、`bytesOut` 和 `p95Ms`，分位值按合并后的耗时分布估算。聚合维度不保存请求路径或查询参数。

`logs[].revision` 记录 HTTP 请求选路时的配置版本。响应跨越一次发布时，仍归入请求使用的原版本。四层记录及未进入选路的请求使用 0。`logs[].service` 给出实际选择的服务 ID，普通代理因服务来源规则被拒绝时记录拒绝它的服务，未选服务时为空字符串。读取旧版响应时兼容这两个字段缺省的情况。

| 字段 | 分组与边界 |
|---|---|
| `services` | 按事件发生时选定的服务 `id` 分组，覆盖各协议。路由改指其他服务后，旧计数仍归原服务。最多保留 1024 个服务 ID，后续新 ID 合并为 `<other>` |
| `apis` | 按 HTTP 路由 ID `route` 与方法 `method` 分组。命中的静态路由或被拒绝的请求也可计入，未匹配和四层流量不计入。最多保留 2048 个组合，后续新组合汇入 `route=<other>`、`method=*` |

### 2、读取推理服务统计

普通代理仅在上游服务设置 `llm=true` 时采集推理统计，支持 `http`、`https`、`h2c`，默认关闭。AI 路由自动观察实际选中服务返回的推理响应。模型列表由网关本地生成，不计入推理统计。首条记录前 `GET /metrics` 省略 `llm`。有记录时 `llm` 返回进程累计值，`llm.services` 按服务 `id` 拆分，最多保留 256 个服务 ID，其余汇入 `<other>`。

除请求数、错误数和进出字节数外，整体与服务项共用以下字段。

| 字段 | 解释 |
|---|---|
| `inputTokens`、`outputTokens`、`usageSamples` | 前两项为上游报告的输入与输出用量总和。仅统计成功响应中能读取到完整用量的样本。`usageSamples=0` 表示缺少可用样本，不能据此判定消耗为零 |
| `streams` | 响应类型为 `text/event-stream` 的次数 |
| `firstByteMs` | 有数据帧的请求从开始到首个非空响应数据帧的平均毫秒数，无样本时为 `null`。数据帧可能只含元数据，因此此值不能用作首个模型令牌耗时 |

被动观察仅解析未压缩的 `application/json`、`application/*+json` 和 SSE 响应。单个 JSON 或 SSE 事件的观察上限为 64 KiB，整个 SSE 流的观察上限为 8 MiB，最多同时观察 128 个响应。压缩、超限或没有空余观察名额时，仍可累计请求数、字节数等基础统计。只有状态为 2xx 且具备完整用量时才纳入样本，同一响应采用最后一次有效累计值。

AI 路由的非流式适配器已解析 JSON 时可直接提交输入和输出用量，大向量响应也能纳入样本。AI 路由的流式适配器在成功结束时提交最后一对完整数字，不需要再次解析或占用被动观察名额。中断、错误或缺少用量时不补算。

### 3、核对 AI 部署统计

已配置部署时，具备 `metrics:read` 的访问密钥或登录会话可从 `GET /metrics` 读取 `ai.targets`。按 `id` 与当前快照中的 `aiTargets` 关联，查询别名、路由和服务。未配置部署时省略 `ai`。读取部署配置另需 `config:read`。

| 字段 | 含义 |
|---|---|
| `requests`、`errors` | 请求通过参数转换并获准使用部署时计一次尝试。以非 2xx 结束的尝试计入错误。一次业务请求可能从主部署切换到备用部署，跨部署求和会重复计入同一业务请求 |
| `active` | 当前占用的部署并发名额，含流式传输 |
| `limited` | 当前部署因并发上限、每分钟额度或冷却拒绝尝试的次数。触发全局 AI 限制时尚未选部署，不计入此项 |
| `quotaLimited` | 因 RPM 或 TPM 达限拒绝的累计次数，包含在 `limited` 中 |
| `windowRequests`、`windowTokens` | 当前固定窗口内准入的请求数及同窗口成功上报的输入与输出 Token 总数 |
| `windowRemainingSeconds` | 当前窗口剩余秒数，向上取整。窗口未开始或已过期时，三个窗口字段均为 0 |
| `cooldownSeconds` | 剩余冷却秒数，向上取整。上游返回 `429` 或 `503` 时采用单个 `Retry-After` 十进制秒值，最少 1 秒、最多 300 秒。缺失、重复、日期或无效值按 10 秒处理。已有更长冷却时保留原截止时间 |
| `inputTokens`、`outputTokens`、`usageSamples` | 按部署累计的输入、输出用量及有效样本数，与 `llm.services` 是同一批响应的不同汇总维度，不能累加作为账单 |

相同部署 ID 下，调整权重、优先级、别名或限额时保留当前计数和冷却状态。变更 `provider`、`serviceId`、`model`、`basePath` 或 `keyEnv` 时重新累计。移除部署后当前统计中不再返回该行。

## 七、处理错误与验证契约

有请求体的操作使用 `application/json`。本地登录、账号及访问密钥管理接口上限 8 KiB，配置、试算和导入操作上限 8 MiB。响应带有新生成的 `X-Request-Id`。业务错误通常以 JSON 的 `error` 字段说明原因，客户端应先检查状态和响应类型，再解析正文。

| 状态 | 处理方式 |
|---|---|
| `400`、`413`、`415` | 检查路径参数、JSON 语法、体积和内容类型，框架可能返回纯文本 |
| `401`、`403` | 分别检查凭据是否有效、角色或初始化条件是否满足。账号和访问密钥管理要求管理员登录会话。用密钥调用其他接口时检查授权范围。SSO 兑换失败时还需检查一次性凭据、来源及本地账号授权 |
| `404` | 核对接口路径、待删除账号、访问密钥 ID 和 OIDC 是否已启用 |
| `409` | 核对版本、初始化状态、账号是否重复、本地管理员保护、OIDC 绑定冲突、解绑条件或访问密钥数量 |
| `422` | 检查字段、未知属性、资源引用、端口占用、文件或历史版本。本地登录、账号及访问密钥管理接口的 JSON 提取失败统一返回此状态，其他接口的字段解码失败可能返回文本 |
| `429` | 降低登录或密码操作频率，再退避重试 |
| `500`、`503` | 检查身份服务、数据库与后台任务。`/healthz` 的 `503` 使用空响应体，恢复失败时仍可通过管理端修正配置 |

在已安装 `openapi-spec-validator` 的开发环境，从仓库根目录执行以下检查。第一条检查两份接口定义，第二条检查文档结构与相对链接。跨资源约束、文件可用性和监听冲突仍需在目标实例预览时验证。

```bash
python3 -m openapi_spec_validator docs/10-developer-api/openapi.yaml docs/10-developer-api/ai-openapi.yaml
npm run docs:check:strict
```
