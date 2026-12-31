# 管理 API

> **对应代码**
> - `src/admin.rs` — 管理路由、响应、角色检查与就绪探针
> - `src/auth.rs`、`src/auth/login.rs`、`src/auth/accounts.rs` — 登录、凭据及账号管理
> - `src/model.rs`、`src/routing/simulation.rs` — 配置模型与路由试算
> - `src/runtime.rs`、`src/history.rs` — 预览、发布、版本与审计
> - `src/tls.rs`、`src/metrics.rs` — 证书和统计
>
> **维护提示** — 调整路径、权限、字段、默认值或错误处理时，连同同目录的 OpenAPI 定义和控制台调用方一起核对
> **最后验证** — 2026-12-31（macOS 下核对源码、OpenAPI 结构和请求示例，主要流程另经真实网关冒烟和浏览器测试）

## 一、确认管理入口

管理端默认使用 `http://127.0.0.1:9080`。可用 `--admin` 或 `GATEPINE_ADMIN` 改变监听地址。该端口直接提供 HTTP，跨主机访问时应在受控管理网络中使用加密通道。下文除 `/healthz` 外，路径都以 `/admin/v1` 为前缀。[OpenAPI 3.1 接口定义](./openapi.yaml)列出了完整路径、请求体和返回类型。

在默认地址执行以下只读检查。第一个请求返回 `initialized`、`requiresBootstrapToken` 和 `version`。第二个请求只返回状态码，`200` 表示运行快照就绪，`503` 表示尚未就绪。空配置也可以就绪，因此还需单独验证业务入口和上游。

```bash
curl -fsS http://127.0.0.1:9080/admin/v1/status
curl -sS -o /dev/null -w '%{http_code}\n' http://127.0.0.1:9080/healthz
```

## 二、建立身份并选择权限

首次使用时检查 `GET /status`。若 `initialized` 为 `false`，用 `POST /bootstrap` 提交 `username`、`password` 建立管理员。已配置非空 `GATEPINE_BOOTSTRAP_TOKEN` 时必须同时提交 `bootstrapToken`。未配置令牌时只能从回环地址直连，携带 `Forwarded`、`X-Forwarded-For` 或 `X-Real-IP` 的连接无法按本机初始化。远程看到 `requiresBootstrapToken` 为 `true` 时，应先核对服务端是否配置了初始化令牌。

账号创建后用 `POST /login` 提交账号和密码。初始化和登录都返回 `token`、`username`、`role`。每次鉴权仅发送一个 `Authorization` 请求头，使用 `Bearer` 方案。会话有效期 12 小时，每个账号最多保留 16 个会话。服务令牌有效期 90 天，实例最多保留 256 个有效服务令牌。业务侧的 `X-API-Key` 由路由策略独立校验。

| 调用身份 | 允许的操作 |
|---|---|
| 无管理凭据 | `GET /healthz`、`GET /status`、`POST /bootstrap`、`POST /login`。初始化另有来源和令牌条件 |
| 所有管理角色，包括 `viewer` | `GET /me`、`POST /logout`、读取配置和历史、预览、试算、查看证书、审计及统计 |
| `operator` 和 `admin` | 额外允许 `POST /publish`、`POST /rollback` |
| `admin` 会话或同角色服务令牌 | 额外允许 `POST /certificates/import` |
| 仅 `admin` 登录会话 | `GET /users`、`PUT /users/{username}`、`DELETE /users/{username}`、`GET /tokens`、`POST /tokens`、`DELETE /tokens/{id}` |

账号名为 1 至 64 个英文字母、数字、点、下划线或短横线，排除 `.` 和 `..`。新密码为 12 至 256 个字符且不能全为空白。保存账号时 `role` 必填，省略 `disabled` 会将其设为 `false`。创建时请提交密码并设置 `createOnly` 为 `true`，以免覆盖同名账号。更新时省略密码即可保留原密码。修改密码、角色或停用状态会同时撤销该账号的会话和服务令牌。实例必须保留至少一名可用管理员。

签发服务令牌时提交 `name` 和 `role`，仅签发响应包含明文。令牌列表返回 `id`、名称、角色、所有者、创建时间和过期时间。`GET /me` 对服务令牌返回的用户名为 `token:<id>`。`POST /logout` 撤销本次请求所用的凭据，自动化客户端使用长期令牌时要留意这一行为。

## 三、预览、试算和发布

一次发布替换实例的完整配置。先读取 `GET /config` 的 `revision`、`config` 和 `ready`，再复制并修改整个 `config`。**省略的资源集合会变为空数组，提交空对象会清空所有配置资源。** 资源字段和协议组合见[配置说明](../03-config/01-configuration.md)。

1. 将读取到的 `revision` 写入 `baseRevision`，连同候选 `config` 交给 `POST /preview`。响应包含 `changes`、`warnings` 和按模型补全默认字段的 `config`。预览会检查文件、证书和引用，临时预绑定新增或变化的监听端口。预览结束后释放临时端口，Docker 宿主机映射及外部可达性仍需单独验证。
2. 调用 `POST /simulate` 时提交候选 `config` 与 `listenerId`。HTTP(S) 需要 `host`，默认方法为 `GET`，默认路径为 `/`，可附加 `headers` 和 `query`。TLS 透传用 `host` 表示 SNI。试算仅判断路由，无法证明策略放行或上游连通。未命中也返回 `200`，此时 `action` 为 `noMatch`，`routeId` 为空。
3. 核对差异后向 `POST /publish` 提交相同基线、完整候选配置及 `reason`。原因须含非空白字符，最多 300 个字符。服务端再次校验并创建新版本，成功返回 `revision`、`config` 和 `ready`。
4. 收到 `409` 时重新读取当前配置，合并并重新预览。连接中断时发布任务可能仍在执行，先核对 `GET /config` 和 `GET /revisions`，确认结果后再决定是否重试。

[接口定义](./openapi.yaml)中的预览和发布示例假定隔离实例处于版本 0。试算示例将 `app.example.org` 的 `/api/items` 匹配到路由 `api`，目标服务为 `app`，去掉前缀后的路径为 `/items`。可以先单独试算，无需启动示例上游或发布任何配置。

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
| `GET /metrics/prometheus` | 使用管理凭据拉取 Prometheus 0.0.4 文本，可为采集器单独签发 `viewer` 服务令牌 |
| `GET /audit` | 合并配置事件和最近 200 条身份事件，按时间倒序返回最多 300 条。变更原因会进入审计，避免填写密钥 |

## 六、处理错误与验证契约

有请求体的操作使用 `application/json`。身份接口上限 8 KiB，配置、试算和导入操作上限 8 MiB。响应带有新生成的 `X-Request-Id`。业务错误通常以 JSON 的 `error` 字段说明原因，客户端应先检查状态和响应类型，再解析正文。

| 状态 | 处理方式 |
|---|---|
| `400`、`413`、`415` | 检查路径参数、JSON 语法、体积和内容类型，框架可能返回纯文本 |
| `401`、`403` | 分别检查凭据是否有效、角色或初始化条件是否满足。账号和令牌管理要求管理员登录会话 |
| `404` | 核对接口路径、待删除账号或待撤销令牌 ID |
| `409` | 核对版本、初始化状态、账号是否重复、最后一名管理员保护或令牌数量 |
| `422` | 检查字段、未知属性、资源引用、端口占用、文件或历史版本。身份接口的 JSON 提取失败统一返回此状态，其他接口的字段解码失败可能返回文本 |
| `429` | 降低登录或密码操作频率，再退避重试 |
| `500`、`503` | 检查身份服务、数据库与后台任务。`/healthz` 的 `503` 使用空响应体，恢复失败时仍可通过管理端修正配置 |

在已安装 `openapi-spec-validator` 的开发环境，从仓库根目录执行以下检查。第一条检查接口定义，第二条检查文档结构与相对链接。跨资源约束、文件可用性和监听冲突仍需在目标实例预览时验证。

```bash
python3 -m openapi_spec_validator docs/10-developer-api/openapi.yaml
npm run docs:check:strict
```
