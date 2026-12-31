# 配置模型与混合站点

> **对应代码**
> - `src/model.rs` — 资源及 JSON 字段
> - `src/routing.rs`、`src/web.rs` — 选路、路径处理与请求分发
> - `src/runtime.rs`、`src/admin.rs` — 预览、资源准备、发布及恢复
> - `src/stream.rs`、`src/policy.rs` — 四层会话和 HTTP 策略
> - `src/acl.rs`、`src/routing/validation.rs` — 服务访问名单、备注、重写和重定向校验
> - `src/routing/redirect.rs`、`src/policy/validate.rs` — 同站重定向的查询串与响应头限制
> - `src/acl/trusted.rs`、`src/pool/limits.rs`、`src/policy/consumer.rs` — 可信代理、服务并发与调用方额度
> - `examples/mixed-site.json` — 本机 HTTP、TCP、UDP 组合示例
>
> **维护提示** — 修改配置字段、匹配优先级、默认值、资源校验或示例端口时同步核对
> **最后验证** — 2027-01-01（macOS ARM64 独立实例实测混合站点、四层回包和配置恢复。另用回环请求核对可信代理、服务限额、业务密钥与调用方额度。稳定灰度、节点保持和同站重定向保留查询串已在隔离实例复验。回源 Host 在 macOS ARM64 和 Linux x86_64 真实回环核对 5 种选择）

## 一、配置的提交单位

[混合站点示例](../../examples/mixed-site.json)是一份完整的 `Config`。控制台和管理 API 共用该模型。实例从数据目录的 `gateway.db` 恢复已发布版本，直接编辑示例文件不会改变运行状态。

**每次发布都会替换整份配置。** 在已有实例上应先读取 `GET /admin/v1/config`，以响应中的 `config` 为基础合并修改，保留其他站点的所有资源。字段名使用小驼峰，未知字段会导致解析失败。缺省的集合按空集合处理，遗漏整组资源可能导致它们被移除。

| 根字段 | 用途 | 主要引用 |
|---|---|---|
| `listeners` | 入口地址、端口、协议、连接上限与可信代理 | HTTPS 的 `certificateIds` 指向证书 |
| `services` | 上游协议、节点、访问名单、超时、探活与可选推理统计 | 每个 `endpoints` 节点提供 `host` 与 `port` |
| `routes` | 选择入口、匹配请求，执行代理、静态文件、重定向、聚合或 AI 动作 | `listenerId` 指向入口，代理的 `serviceId` 指向服务，`policyIds` 绑定策略 |
| `certificates` | 已导入的证书及私钥文件引用 | `certFile` 和 `keyFile` 相对数据目录的 `certs/` 解析 |
| `policies` | 内置访问控制、配额、请求与响应处理 | 多条 HTTP 路由可以复用一个策略 ID |
| `aiTargets` | 可选模型部署，空数组在输出中省略。上限 512 条 | `routeId` 绑定 AI 路由，`serviceId` 绑定 HTTP(S) 服务 |

同类资源的 `id` 需唯一，限 1 至 64 个 ASCII 字母、数字、点、下划线或连字符，不能单独使用 `.` 或 `..`。重命名要在同一份配置内修改所有引用。准备发布时检查字段、重复项、协议兼容性、目录、证书及新增监听端口。即使预览成功，也要分别确认上游可用性与容器端口映射。

服务、路由和策略均可用 `note` 填写中文备注，例如“华东订单 · 只读接口”。默认空串，最多 512 个字符，单行，不得含控制字符或行、段分隔符。备注随配置版本保存，不参与匹配或资源引用，不应填写密码和访问密钥。

## 二、监听器与上游

入站协议与回源协议分开配置。监听地址 `bind` 使用本机 IPv4 或 IPv6 地址，`port` 填 1 至 65535 的整数。仅需本机访问时使用回环地址。容器内的 `127.0.0.1` 指向容器本身，使用宿主机端口映射时要同时调整容器内监听地址和宿主机发布范围。

| `listeners[].protocol` | 可用动作与上游 | 配置重点 |
|---|---|---|
| `http`、`https` | `proxy` 到 `http`、`https`、`h2c`，或 `static`、`redirect`、`aggregate`、`ai` | `https` 在网关终止 TLS，需要 `certificateIds`，其他协议不得绑定入口证书。明文 HTTP/2 上游选 `h2c` |
| `tcp` | `proxy` 到 `tcp` | 按监听入口选定目标，不填域名、HTTP 路径或方法 |
| `tls` | `proxy` 到 `tcp` | 透传 TLS，必须填写 `host`，按可见 SNI 匹配或使用 `*`。实际握手和证书由上游负责 |
| `udp` | `proxy` 到 `udp` | 按来源保留回包映射。同一地址的 TCP 和 UDP 可用相同数字端口 |

`maxConnections` 为单监听上限。设为 0 时 TCP 类入口只受实例总上限约束，UDP 每个入口默认最多 1024 个会话。实例总上限默认 8192，可用 `--max-connections` 调整。每个服务需要 1 至 256 个不同的主机与端口组合。四层路由 `idleSeconds` 为 0 时，TCP 和 TLS 使用 300 秒，UDP 使用 30 秒。

| 服务字段 | 省略时的行为 | 调整建议 |
|---|---|---|
| `endpoints[].weight`、`backup` | 权重 0 按 1 处理，默认主节点 | 权重最大 1000，主节点间默认按权重轮询。启用节点保持的路由按权重为来源选点。没有可用主节点时才选备用节点 |
| `healthPath` | 空值关闭主动检查 | HTTP 填以 `/` 开头的健康端点路径，TCP 填 `tcp` 检查建连，UDP 必须留空 |
| `healthHost` | 空值沿用默认主机 | 仅为已启用路径探活的 HTTP、HTTPS 或 h2c 服务指定主机名或 IP，可附端口。IPv6 使用方括号。区别于 [TLS 校验名称](../04-modules/03-dns.md) |
| `attemptTimeoutMs` | 0 沿用总时限 | 每次建连或等待响应头的上限，不得大于有效的总时限，不改变可重试方法和次数 |
| `endpoints[].drain` | 默认关闭 | [维护节点](../04-modules/05-maintenance.md)停止接收新请求，已有流继续结束，主动探测继续运行 |
| `timeoutMs`、`retries` | 30,000 毫秒，额外重试 0 次 | 超时上限 3,600,000 毫秒，最多重试 5 次。HTTP 各次尝试共用等待响应头的预算，仅允许符合条件的无正文请求重试。四层只在连接建立阶段尝试其他节点 |
| `maxInFlight` | 0，关闭并发限制 | HTTP、HTTPS、h2c 服务可设为 1 至 1,000,000。所有引用同一服务的路由共享名额，用尽即返回 503，不排队 |
| `responseIdleMs` | 0，关闭正文空闲超时 | HTTP、HTTPS、h2c 服务可设为 1 至 86,400,000 毫秒。限制读取上游响应体时等待下一帧的时间。WebSocket 升级后不适用 |
| `serverName` | HTTPS 使用节点主机校验证书 | 仅 HTTPS 可指定 TLS 校验名，同时影响默认回源和探活主机 |
| `preserveHost`、`hostHeader` | `false` 且省略 `hostHeader`，使用目标节点模式 | 仅 HTTP、HTTPS、h2c 的普通代理可选择其他模式。详见本节第 5 项 |
| `allowIps`、`denyIps` | 空列表，无服务级来源限制 | 各最多 256 项，填写 IPv4、IPv6 或 CIDR。先拒绝黑名单，非空白名单只放行其中的地址 |
| `llm` | `false` | 仅 `http`、`https`、`h2c` 允许设为 `true`。启用后对该服务的代理响应观察推理用量，普通服务不解析用量 |

### 1、限制上游服务的访问来源

服务级名单作用于所有指向同一个服务的代理路由。下面是 `services` 数组中的单个对象，允许示例网段中的客户端访问数据库，但拒绝其中的 `192.0.2.7`。示例地址需替换为网关实际看到的客户端来源。

```json
{
  "id": "inventory-db",
  "note": "库存库 · 内网只读入口",
  "protocol": "tcp",
  "endpoints": [{"host": "db.internal.example", "port": 5432}],
  "allowIps": ["192.0.2.0/24", "2001:db8:1::/64"],
  "denyIps": ["192.0.2.7"]
}
```

默认使用套接字对端地址。经过负载均衡、地址转换或容器网络时，先核实网关实际看到的对端。只有 HTTP 和 HTTPS 业务监听器可以配置可信前置代理。四层服务始终使用直接连接方的地址。HTTP 还可在路由绑定的策略上设置名单。两级检查均通过才能继续。静态文件和重定向没有上游服务，应直接在路由上绑定策略。

### 2、选择具体业务的协议

SSH、数据库和缓存使用 `tcp` 服务。为每个独立入口建立监听和代理路由。gRPC 明文回源使用 `h2c`，加密回源选择支持 HTTP/2 的 `https` 服务。具体选型与会话行为见[业务流量处理](../04-modules/01-data-plane.md)。

### 3、从前置代理还原客户端 IP

仅当入口代理会覆盖外部传入的 `X-Forwarded-For` 并写入实际对端、后续受控代理会逐跳追加其直接对端时，才配置 `listeners[].trustedProxies`。按监听器列出这些代理的地址或专用网段。不要把普通客户端所在的共享网段列为可信代理。省略或清空数组可恢复直接对端判定。该设置不影响管理 API。

以下是一个 HTTP 监听器片段。先将 `bind` 换成网关可用的内网地址，替换两个示例代理 IP，确认业务端口的网络访问范围。每个监听最多 64 项 IPv4、IPv6 或 CIDR，不允许 `/0`，也不允许多项合并后覆盖全部 IPv4 或 IPv6 地址。IPv4 映射地址按 IPv4 处理。

```json
{
  "id": "web", "protocol": "http", "bind": "192.0.2.20", "port": 8080,
  "trustedProxies": ["192.0.2.10", "192.0.2.11"]
}
```

假设直接连接网关的是 `192.0.2.11`，收到的 `X-Forwarded-For` 为 `198.51.100.7, 192.0.2.10`。从右往左跳过可信代理后，第一个未列入可信范围的地址是 `198.51.100.7`，即本次请求用于访问控制的客户端 IP。若列表中所有地址均可信则取最左地址。直接对端不可信时，网关忽略该头，按直接对端判断来源。

| 可信对端提供的 `X-Forwarded-For` | 处理方式 |
|---|---|
| 多行或逗号分隔的纯 IP | 按接收顺序合并，每项都要符合格式。IPv6 不带方括号和区域标识 |
| 缺失、存在空项、端口、引号、CIDR 或其他非法值 | 400，请核对代理写入方式。来自同一可信对端的健康检查也须带合法来源 |
| 超过 16 个地址或字段值累计超过 1024 字节 | 431，检查代理层级和重复追加 |

预览发布时核对 `trustedProxyChanges` 和 `warnings`。发布后从真实代理入口分别验证允许及拒绝的来源，再在普通代理的上游检查 `X-Forwarded-For` 和 `X-Real-IP` 是否都只包含解析出的单个地址。服务及策略 IP 名单、AI 部署来源筛选共用该结果。路由的请求头条件仍直接匹配原始头，不能用它代替 IP 授权。

### 4、为慢服务保留独立容量

下文的 HTTP 503 对应原生 gRPC 的 `UNAVAILABLE`。网关在服务满载时通过 gRPC 响应头直接结束该流，仍按 503 记入本地日志。详见[回源与长流](../04-modules/01-data-plane.md)。

例如，为一个持续下载服务设置 `"maxInFlight": 16`、`"timeoutMs": 5000`、`"responseIdleMs": 30000`。第 17 个并发回源在名额仍满时被拒绝。已获准的请求须在 5 秒内收到响应头，此后每次等待上游正文的时限为 30 秒，下载总时长可以超过 30 秒。SSE 和 gRPC 的正常静默期可能较长，设置前先核对心跳周期。需要让普通查询不受下载占用时，可把两类流量分到不同服务并分别设置上限，同时核对后端能承受的总并发。

可在 `GET /admin/v1/metrics` 的 `serviceLimits` 中检查在途数、拒绝数和正文超时数。两个开关均设为 0 可停用服务级保护。旧请求、升级连接和计数器如何随版本切换，见[业务流量处理](../04-modules/01-data-plane.md)。

### 5、选择回源 Host

当一个上游承载多个虚拟站点时，先确认它根据哪个名称选站。以下模式作用于该服务的普通代理请求，控制 HTTP/1.1 的 `Host` 或 HTTP/2 的 `:authority`。假设入站主机为 `Shop.Example.org.:8080`，HTTPS 节点为 `192.0.2.40:9443`，`serverName` 为 `origin.example.org`。

| 模式 | 在服务对象中填写 | 该请求的回源主机 |
|---|---|---|
| 目标节点 | 省略两个字段，或仅填 `"preserveHost": false` | `origin.example.org:9443`。没有 `serverName` 时使用节点主机与端口 |
| 保留客户端 Host（兼容模式） | 只填 `"preserveHost": true` | `Shop.Example.org.:8080`。沿用旧行为，HTTP/1.1 可能省略回源协议的默认端口 |
| 保留请求主机与显式端口 | `"hostHeader": {"mode":"requestAuthority"}` | `Shop.Example.org.:8080`。逐字保留大小写、末尾点号和端口写法，包括显式 `:80`、`:443` 或 `:00443` |
| 客户端主机名 | `"hostHeader": {"mode":"requestName"}` | `shop.example.org`。去端口和末尾点号，ASCII 字母转小写，IPv6 保留方括号 |
| 指定 Host | `"hostHeader": {"mode":"fixed","value":"catalog.example.org:443"}` | `catalog.example.org:443`。保留字母大小写和显式端口，省略端口时不会附加节点端口 |

迁移 [Nginx 的显式 `proxy_set_header Host $http_host`](https://nginx.org/en/docs/http/ngx_http_proxy_module.html#proxy_set_header) 时，如果源站区分 `Shop.Example.org.:80` 与 `Shop.Example.org.`，选择 `requestAuthority`。两种写法将分别传给源站，未填写端口时不会补入监听器或节点端口。已有 `preserveHost` 配置保持旧行为。若业务只需去端口的小写名称，可选 `requestName`。

这里保留的是 GatePine 接收到并通过校验的[请求主机](https://www.rfc-editor.org/rfc/rfc9110.html#section-7.2)。前置代理若已改写主机，网关无法还原原始值。与 Nginx 变量的取值范围有以下差异。

- 先用唯一的 `Host` 字段。没有该字段时，可用请求 URI 的主机部分或 HTTP/2 的 `:authority`。两个来源均缺失、`Host` 重复或与 URI 主机冲突时，网关返回 400，不会按空值省略回源主机。
- `requestAuthority` 接受 ASCII 主机名、IPv4 或带方括号的 IPv6。主机名每段 1 至 63 字节，允许字母、数字、下划线和非首尾短横线，主体最多 253 字节，可额外带一个末尾点号。可选端口必须为值在 1 至 65535 之间的十进制数字串。整个值最多 260 字节。含用户信息、空端口、越界端口或其他不合要求的值会在回源前收到 400。

例如，下面这项 `services[]` 配置用固定主机访问商品站点，另向状态站点探活。两类请求都连接 `192.0.2.40:9443`，握手时使用 `origin.example.org` 校验证书。请将示例地址和名称替换为实际值。

```json
{
  "id": "catalog",
  "protocol": "https",
  "endpoints": [{"host": "192.0.2.40", "port": 9443}],
  "serverName": "origin.example.org",
  "hostHeader": {"mode": "fixed", "value": "catalog.example.org:443"},
  "healthPath": "/ready",
  "healthHost": "status.example.org"
}
```

- 设置 `hostHeader` 时将 `preserveHost` 置为 `false` 或省略。恢复默认时移除 `hostHeader`，不要写 `null`。只有 `fixed` 需要且允许 `value`。
- 固定值只填 ASCII 主机名、IPv4 或带方括号的 IPv6，可附加 1 至 65535 的十进制端口，整个值最长 259 字节。主机名总长最多 253 字节，每段 1 至 63 字节，可用字母、数字、下划线和非首尾短横线。省略末尾点号、协议、用户信息和路径。禁止通配符和变量。
- 普通代理开启 `llm` 用量观察后仍可选择五种模式。[模型部署](./03-ai-gateway.md)引用的服务及 [`aggregatePaths` 非空的服务](./07-aggregate.md)只允许目标节点模式。若同一后端需要不同主机规则，分别建服务。
- 变更前检查引用该服务的所有路由和灰度分组。通过[控制台](../11-hosts/05-service.md)预览并发布后，从上游分别核对业务请求与探活，确认实际选中的站点。选站异常时恢复原配置并重新发布。
- 旧版本无法读取未知模式。降级前先发布不含 `requestAuthority` 的兼容配置，保留可由旧版本恢复的备份。

## 三、路由与策略

普通 HTTP 请求先选监听器，再按精确域名、单标签通配域名、默认域名 `*` 的顺序选站点。例如 `*.example.com` 只覆盖一个子域名层级。站点一旦确定，未命中本域名下的路径或条件时返回 404。

1. `pathPrefix` 按完整路径段匹配。除 `/` 本身外不能以斜杠结尾。最长的匹配前缀优先。`/api` 匹配自身及 `/api/orders`，不会匹配 `/apix`。
2. `methods` 是允许的大写方法列表，`headers` 与 `query` 是键值映射，三者各限 32 项。查询参数按表单 URL 编码解码后精确匹配。只要填写了多个条件就须同时满足。同名受检请求头或查询参数出现多次时，相应条件不命中。
3. 同一路径下，符合请求条件的精确匹配优先于前缀匹配。同类规则先比较条件数量，非空方法列表算一项，每个请求头和查询键各算一项。再比较 `priority`，较大者优先。同级可能同时命中的规则会阻止发布，需明确区分条件或优先级。
4. 请求路径中的重复斜杠、点段和编码分隔符会被拒绝。路径改写在选定路由后执行，不会重新匹配另一条路由。

| 动作 | 关键字段和响应 |
|---|---|
| `proxy` | 使用 `serviceId` 选择服务。后端返回的 404 会传给客户端，不会再转到前端首页 |
| `static` | `mount` 是数据目录中 `sites/` 下的相对目录。Unix 上只读访问，禁止隐藏目录和符号链接，仅接受 GET 与 HEAD |
| `redirect` | `redirect` 指定站内绝对路径或 HTTP(S) 网址，`redirectCode` 缺省或 0 使用 307。仅站内路径可启用 `redirectKeepQuery` 保留请求查询串 |
| `ai` | 挂载[模型接口](./03-ai-gateway.md)，自动移除入口前缀。需绑定业务密钥策略和至少一个部署，在部署里选择服务。禁用其他动作、查询条件和路径改写 |
| `aggregate` | [并行读取 JSON](./07-aggregate.md)，须用精确域名或 IP、精确路径、单一 GET 及业务认证。2 至 4 个固定源分别在服务的 `aggregatePaths` 中授权。空许可列表禁止聚合读取，不影响普通代理 |

聚合路由要求 `exactPath` 为 `true`，只接收无查询参数的固定路径。HTTP 代理、静态站点和重定向的 `exactPath` 默认为 `false`。设置为 `true` 时，仅匹配规范化后与 `pathPrefix` 完全相同的路径。例如 `/api?view=list` 可以命中精确的 `/api`，`/api/orders` 仍走下层或前缀规则。查询条件如有配置则另外检查。AI 和四层路由不接受精确路径开关。

下例是 `routes` 中的一条 HTTP 代理规则。每次匹配订单查询接口的请求有 10% 概率交给新服务，子路径不参与本条灰度。使用前须定义两个服务和一个 HTTP(S) 监听器。

```json
{
  "id": "orders-check", "listenerId": "web", "host": "shop.example.org",
  "pathPrefix": "/api/orders", "exactPath": true, "methods": ["GET"],
  "action": "proxy", "serviceId": "orders", "canaryServiceId": "orders-next",
  "canaryPercent": 10, "requestId": true
}
```

只有 HTTP(S) 监听的 `proxy` 路由支持灰度。两个服务须不同，且都使用 `http`、`https` 或 `h2c`。启用时同时指定 `canaryServiceId` 和 1 至 100 的整数 `canaryPercent`，关闭时一起移除或分别设为空串和 0。100% 也要通过主服务来源限制。选中灰度服务后再检查它的来源限制。若遭拒绝或没有可用节点，不会改投主服务。重试仍在所选服务内进行。

默认每次请求独立抽样。给上例增加 `"affinity":{"source":"clientIp"}` 可让同一路由下的相同来源 IP 稳定访问同一版本。若还希望优先使用同一节点，增加 `"sticky":true`。不分灰度时也能单独保持节点。对于共用出口的客户端，可以按内置业务策略验证的调用方保持节点，此时只允许关闭灰度或 100% 切换。字段约束、试算样例和撤回步骤见[稳定灰度与节点保持](./06-affinity.md)。

HTTP(S) 路由的 `requestId` 默认关闭。开启后，每个命中该路由的请求生成一个 UUID v4。网关用同一值写入回源请求、客户端响应的 `X-Request-ID` 和近期访问记录的 `requestId`。客户端、策略或上游提供的同名头不能替换生成值。AI 供应商请求也会收到这个标识。聚合仅在父请求的日志和响应使用该标识，内部 GET 不携带调用方的请求头、身份或请求 ID。仅在需要排查的路由开启，避免把请求 ID 用作身份凭据。

开启 `spa` 后，文件缺失、末段不含点号且 `Accept` 显式接受 `text/html` 时可返回挂载根目录的 `index.html`。给资源目录单独配置更长前缀并关闭 `spa`，可以让浏览器正确收到资源缺失错误。

### 1、改写回源路径或让客户端跳转

以下示例假设 `pathPrefix` 为 `/api`，客户端请求 `/api/orders?page=2`。代理改写保留原查询串，客户端仍然访问原地址。

| 目标 | 配置片段 | 上游实际收到的路径 |
|---|---|---|
| 保留原路径 | `{"stripPrefix":false,"rewritePrefix":""}` | `/api/orders?page=2` |
| 去掉匹配前缀 | `{"stripPrefix":true}` | `/orders?page=2` |
| 替换为另一前缀 | `{"rewritePrefix":"/internal/v2"}` | `/internal/v2/orders?page=2` |

`rewritePrefix` 仅适用于 HTTP 代理，与 `stripPrefix: true` 互斥。目标前缀需为规范路径，除 `/` 外不以斜杠结尾。请求恰好等于匹配前缀时，去前缀得到 `/`，替换则得到目标前缀本身。静态路由只能选择保留或去除前缀。

若要浏览器改用另一个地址，选择 `redirect` 动作。可用状态码为 301、302、303、307、308。默认把配置的固定地址写入 `Location`，不追加原路径尾部或原查询串。地址最多 8192 字节，使用可见 ASCII 字符，中文需按 URL 编码。禁用 `//host` 形式、反斜杠及含用户凭据的绝对网址。

需要给 `/api` 补尾斜杠并保留查询参数时，可在原有 `/api` 前缀代理旁加一条精确路由。请求 `/api?tag=a&tag=b` 会收到指向 `/api/?tag=a&tag=b` 的 301，`/api/` 和 `/api/items` 仍由前缀代理处理。

```json
{
  "id": "api-slash", "listenerId": "web", "host": "portal.example.org",
  "pathPrefix": "/api", "exactPath": true, "action": "redirect",
  "redirect": "/api/", "redirectCode": 301, "redirectKeepQuery": true
}
```

`redirectKeepQuery` 为布尔值，默认 `false`，关闭时配置响应省略此字段。启用时，`action` 必须为 `redirect`，目标必须是以单个 `/` 开头且不含 `?` 或 `#` 的合法站内绝对路径。即使域名相同也不能填写完整网址。绑定的策略不得通过 `responseHeaders` 覆盖 `Location`，原有 `removeResponseHeaders` 禁止移除该头的限制也适用。精确路由独立绑定策略，需按站点要求设置 `policyIds`。只在目标允许接收全部查询参数时启用，空查询和长度限制见[流量处理](../04-modules/01-data-plane.md)。

### 2、给 HTTP 路由绑定访问策略

单条 HTTP 路由最多绑定 16 项不同策略。`allowIps` 与 `denyIps` 各支持最多 256 项 IP 或 CIDR。黑名单优先，多项策略都必须放行。`ratePerSecond` 按策略 ID 共享窗口。`maxBodyBytes` 取非零上限中的最小值。`apiKeyEnv` 只填以 `GATEPINE_KEY_` 开头的环境变量名，业务请求经 `X-API-Key` 验证，变量缺失时返回 503。`requestHeaders` 与 `responseHeaders` 只允许修改非受保护的头。不要将密钥正文写入配置、发布说明或审计详情。

### 3、为多个业务调用方分配权限和额度

同一路由上的客户端需要分开授权、计数或轮换密钥时，使用策略的 `consumers`。每个调用方可以访问绑定这一策略的路由。若某个调用方只能访问其中一部分路由，应拆分策略，分别绑定。业务调用方不能登录管理台，管理 API 另用[访问密钥](../10-developer-api/02-access-keys.md)。

```json
{
  "id": "partner-auth",
  "consumers": [
    {
      "id": "portal", "note": "门户应用",
      "keyEnvs": ["GATEPINE_KEY_PORTAL_A", "GATEPINE_KEY_PORTAL_B"],
      "rpm": 120, "models": ["chat"]
    },
    {
      "id": "worker", "note": "后台作业",
      "keyEnvs": ["GATEPINE_KEY_WORKER"],
      "rpm": 30, "models": ["chat", "embedding"]
    }
  ]
}
```

| 字段 | 取值与生效范围 |
|---|---|
| `consumers` | 省略或空数组表示不启用调用方鉴权。每个策略最多 64 个调用方，整份配置最多 1024 个。同一条路由只能有一组非空调用方，不能再配 `apiKeyEnv` |
| `id`、`note` | ID 在本策略内唯一，遵循资源 ID 规则。备注可省略，最多 512 个字符，单行 |
| `keyEnvs` | 1 至 4 个进程环境变量名，策略内不得重复。名称最长 128 字节，以 `GATEPINE_KEY_` 开头，后面至少一个大写字母、数字或下划线。值为 1 至 4096 个可见 ASCII 字符，不含空格 |
| `models` | 仅 AI 路由生效，最多 128 个不同的[公开别名](./03-ai-gateway.md)。空列表允许访问该路由按来源放行的全部别名。可先配置尚未部署的别名 |
| `maxConcurrency` | 每个调用方同时进行的 HTTP 请求上限，0 至 1,000,000，省略或 0 关闭。覆盖响应正文，取消、超时或结束释放。WebSocket 仅计握手阶段 |
| `tpm` | 每 60 秒内 AI 路由已知输入与输出 Token 合计软限，0 至 4,294,967,295，省略或 0 关闭。达到上限时拒绝后续 AI 请求，不限制普通路由 |
| `rpm` | 每分钟请求数上限，0 至 1,000,000，省略或 0 关闭上限。调用方自己的多把密钥以及多条路由共享此额度 |

普通 HTTP 请求使用单个 `X-API-Key`，AI 也接受单个 Bearer 凭据。无效或缺失凭据返回 401。该策略没有可用密钥，或同一密钥值同时属于不同调用方时，相应请求返回 503。成功验证后，网关移除业务密钥再继续处理。普通代理默认保留应用自己的 `Authorization` 头，AI 路由不允许混发两种业务凭据。

每个调用方按策略 ID 和调用方 ID 在本实例内计数，从首次准入起算 60 秒。超过上限返回 429 和 `Retry-After`。合法的本地跨域预检不占调用方额度。后续业务错误、模型列表查询也计一次，代理重试和 AI 切换部署不重复计入。

并发已满时返回 429，建议 1 秒后重试。RPM 或 TPM 超限时返回本窗口剩余秒数。TPM 在 AI 请求成功结束后才按提供方已报告的用量计入，并发请求可能超额。例如额度 100，同时在途的两个响应各报告 60，本窗已知用量可达 120。过窗回报增加 `lateUsage`，不会扣下一个窗口。未知用量不计作已知零值，切换部署不重复记账。这些指标用于流量治理，不能单独用于结算。

策略还可设置 `"plugin":{"id":"identity-v1","credential":"bearer","timeoutMs":500,"report":false}`。需先在宿主机配置[本机扩展](../04-modules/04-extensions.md)。同一 HTTP 路由最多绑定一个插件。`credential` 缺省或 `none` 不发送凭据，`bearer` 显式消费普通业务的 Authorization Bearer，后端不会收到它。AI 路由只能用前一种方式，业务密钥要求不变。插件拒绝或不可用时不回源，预检由内置规则处理，试算不运行插件。

**轮换时保持两个 ID 不变。** 在网关启动环境中为同一调用方准备两个不同的密钥值，发布含两个变量名的策略，验证新密钥后切换客户端。再移除旧变量名并发布，确认旧密钥返回 401。新环境变量需重启进程后才能读取，预置在进程内的变量可通过发布切换。轮换、修改额度或临时取消额度上限都保留计数。删除调用方后重建或重启实例会重新计数。回滚到包含旧引用的版本时，若旧变量仍有效，旧密钥也会恢复可用。

撤销最后一个调用方时，应同时停用相关路由或配置替代鉴权。直接清空 `consumers` 会取消普通路由上的这项保护。AI 路由缺少鉴权，或仍配置 `affinity.source=consumer` 的路由失去调用方策略，都会导致预览失败。

### 4、配置跨域访问

每个策略可以按方向设置或删除头字段，例如 `"removeRequestHeaders": ["X-Debug"]` 和 `"removeResponseHeaders": ["X-Powered-By"]`。两个列表默认为空，各限 32 项，每个名称不超过 128 字节，忽略大小写。删除会清除所有同名值。单个策略内同一方向不允许重名或同时设置和删除一个字段。多项策略按绑定顺序处理，后面的操作可以改变前面的结果。认证、逐跳、跨域和代理来源等字段受保护，协议状态与内容描述等字段另有删除限制，参见[管理接口](../10-developer-api/01-management-api.md)。

下面是 `policies` 数组中的单个对象。在目标 HTTP 路由的 `policyIds` 中加入 `portal-cors` 后才会生效。来源应为浏览器实际发送的协议、主机和可选端口，不包含页面路径。

```json
{
  "id": "portal-cors",
  "corsOrigins": ["https://portal.example.com", "https://ops.example.com"],
  "corsCredentials": true,
  "corsHeaders": ["Content-Type", "X-Request-ID"],
  "corsMaxAge": 600
}
```

| 字段 | 约束 |
|---|---|
| `corsOrigin`、`corsOrigins` | 单值与数组二选一。最多 64 个不同来源，每个最多 512 字节，使用规范的 HTTP(S) 来源，省略默认端口和尾斜杠。`*` 必须单独使用 |
| `corsCredentials` | 默认关闭，开启后不得使用 `*` |
| `corsHeaders` | 最多 64 个请求头名称，大小写不敏感、不得重复，单项最多 128 字节，不接受 `*`。空列表允许预检提出的合法头名称 |
| `corsMaxAge` | 整数秒，范围 0 至 86400。0 表示不发送 `Access-Control-Max-Age` |

未配置来源时，其他跨域选项需保留默认值。同一路由绑定的多个跨域策略需使用相同的来源集合、头名称集合、凭据开关与预检缓存时长。同一路由也不能指定不同的 `apiKeyEnv`。跨域配置只影响浏览器的跨域访问行为，业务仍需单独配置身份验证。

## 四、在独立实例复现示例

示例使用 macOS 或 Linux 上的本机进程，只监听回环地址。先确认 9080、8080、9000/TCP 和 9000/UDP 可用。在仓库根目录使用已构建的调试二进制启动临时数据目录。

```bash
DEMO_DIR="$(mktemp -d)"
mkdir -p "$DEMO_DIR/sites/portal/assets"
printf '%s\n' '<h1>GatePine demo</h1>' > "$DEMO_DIR/sites/portal/index.html"
printf '%s\n' 'console.log("GatePine")' > "$DEMO_DIR/sites/portal/assets/app.js"
./target/debug/gatepine --data-dir "$DEMO_DIR"
```

在本机打开 `http://127.0.0.1:9080` 初始化管理账号。进入“系统 → 访问密钥”，为本次试用创建一个临时的 `operator` 密钥，勾选读取配置和发布与回滚。在另一终端准备测试上游。HTTP 可在独立的临时目录用以下命令提供一个测试文件。TCP 和 UDP 需要分别在 9200/TCP 和 9100/UDP 运行能返回数据的测试服务。

```bash
ORIGIN_DIR="$(mktemp -d)"
printf '%s\n' 'orders origin' > "$ORIGIN_DIR/orders"
python3 -m http.server 18080 --bind 127.0.0.1 --directory "$ORIGIN_DIR"
```

通过管理 API 读取当前版本，仅在新实例确认为 0 时使用下列命令生成请求体。需要安装 `jq`。输出中的 `config` 就是示例文件，不包含证书和凭据。

```bash
jq '{baseRevision:0,config:.,reason:"发布本机混合站点"}' examples/mixed-site.json
```

用具有发布权限的管理身份，先把该请求体交给 `POST /admin/v1/preview`，核对 `changes` 和 `warnings`，再将相同请求体交给 `POST /admin/v1/publish`。以下 Python 示例仅连接本机演示实例。在仓库根目录运行，通过终端输入演示实例的访问密钥，完成后及时撤销。

```bash
python3 - <<'PYTHON'
import getpass, http.client, json, pathlib
token = getpass.getpass("演示实例访问密钥 ")
headers = {"Authorization": "Bearer " + token, "Content-Type": "application/json"}

def api(path, payload=None):
    conn = http.client.HTTPConnection("127.0.0.1", 9080, timeout=10)
    try:
        conn.request("POST" if payload else "GET", "/admin/v1/" + path, payload, headers)
        response = conn.getresponse()
        body = response.read().decode()
        if response.status != 200:
            raise SystemExit(f"{response.status} {body}")
        return json.loads(body)
    finally:
        conn.close()

if api("config")["revision"] != 0:
    raise SystemExit("只允许空白演示实例")
config = json.loads(pathlib.Path("examples/mixed-site.json").read_text(encoding="utf-8"))
payload = json.dumps({"baseRevision": 0, "config": config, "reason": "发布本机混合站点"})
print(api("preview", payload))
if getpass.getpass("核对预览后输入 yes 发布，其他输入取消 ") == "yes":
    print("当前版本", api("publish", payload)["revision"])
PYTHON
```

成功后版本号为 1。收到 409 时重新读取当前版本并核对差异，不能直接覆盖。如果端口已占用、挂载目录不存在或证书无效，应先修正条件再预览。

```bash
curl --noproxy '*' --resolve demo.example.com:8080:127.0.0.1 'http://demo.example.com:8080/api/orders?page=2'
curl --noproxy '*' --resolve demo.example.com:8080:127.0.0.1 -H 'Accept: text/html' http://demo.example.com:8080/apix
curl --noproxy '*' --resolve demo.example.com:8080:127.0.0.1 -I http://demo.example.com:8080/assets/missing.js
```

| 测试请求 | 预期结果 |
|---|---|
| `/api/orders?page=2` | 命中 `api`，后端收到 `/orders?page=2`，正文为 `orders origin` |
| `/apix` 并接受 HTML | 命中 `site`，返回演示首页 |
| `/assets/missing.js` | 命中 `assets`，返回 404 |
| 连接 127.0.0.1 的 9000/TCP | `queue-in` 转给 9200/TCP |
| 向 127.0.0.1 的 9000/UDP 发送报文 | `metrics-in` 转给 9100/UDP，响应通过原入口回传 |

测试结束后停止演示实例和测试上游。需要在线恢复初始空配置时，只对这个演示实例调用 `POST /admin/v1/rollback`，传入 `{"baseRevision":1,"revision":0,"reason":"结束演示"}`。恢复会产生新版本 2，原发布记录仍可查询。
