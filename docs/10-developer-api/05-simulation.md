# 试算请求与对照草案

> **对应代码**
> - `src/admin.rs` — 读取权限与当前版本检查
> - `src/routing/simulation.rs` — 单次试算、来源判断和版本对照
> - `src/affinity.rs`、`src/routing/simulation/decisions.rs` — 来源分组、候选服务与分支结果
> - `src/routing/simulation/comparison.rs`、`scripts/check-aggregate.py` — 关联服务变化与聚合契约检查
> - `tests/test_simulation.py` — 隔离网关和真实回环请求对照
>
> **维护提示** — 修改路由优先级、来源解析、跨域、策略顺序或模拟输入时核对实际转发与试算
> **最后验证** — 2027-01-01，按接口和代码静态核对，运行情况见[工程进度](../../PROGRESS.md)

## 一、什么时候使用

批量修改路由时，先用已知的域名、路径和来源样例对照生效版本与草案。下列接口需要管理会话或具有 `config:read` 的[访问密钥](./02-access-keys.md)，观察者可以使用。业务凭据不能用于管理入口。

| 管理接口 | 请求 | 结果 |
|---|---|---|
| `POST /admin/v1/simulate` | 候选 `config` 与一组样例字段放在同一对象 | 按候选配置试算，返回一个匹配结果 |
| `POST /admin/v1/simulate/compare` | `baseRevision`、候选 `config` 和 `samples` 数组 | 用同一组样例对照同一份已生效快照和草案，按输入顺序返回变化 |

两者都在管理端离线计算。只校验配置结构、引用、路由、策略与 AI 部署规则，不绑定端口、读取证书或站点文件、不加载业务密钥、不执行插件、不连接上游、不计入业务流量或业务额度。管理凭据本身仍按正常管理请求鉴权和计数。模拟完成后还需要执行[配置预览与发布](./01-management-api.md)。

## 二、构造样例

`listenerId` 必填。HTTP(S) 的 `host` 填实际请求域名，可以带端口，TLS 透传填 SNI。TCP、UDP 不按域名区分。HTTP(S) 的 `path` 默认为 `/`，`method` 默认为 `GET`，`headers` 和 `query` 为字符串到字符串的映射。路径可含原始查询串，同一个查询名出现多次时，要求该名称的路由条件不会命中。四层监听忽略 HTTP 专属字段。

可选 `peerIp` 为直接连接网关的一跳，使用不带端口、方括号和网段长度的 IPv4 或 IPv6 地址。要验证可信代理，填入代理的测试地址，在 `headers` 指定 `X-Forwarded-For`。省略或留空时不会借用管理客户端的地址。只提交虚构值。地址、转发链、请求头值和查询串不在试算结果中展开，路径、配置标识和挂载目录仍可见。

以下示例假定已读取当前 `revision` 为 0，尚无网站。对照接口会将两个样例的生效侧标为 `noMatch`，草案侧第一个样例为 `pass`，第二个为 `deny` 且 `status` 为 403。要单独试算，只保留 `config`，将一条样例的字段移到根对象。

```json
{
  "baseRevision": 0,
  "config": {
    "listeners": [{"id": "web", "bind": "127.0.0.1", "port": 18080, "protocol": "http"}],
    "services": [{
      "id": "orders", "protocol": "http", "allowIps": ["192.0.2.0/24"],
      "endpoints": [{"host": "127.0.0.1", "port": 28080}]
    }],
    "routes": [{
      "id": "api", "listenerId": "web", "host": "app.example.org",
      "pathPrefix": "/api", "stripPrefix": true, "action": "proxy", "serviceId": "orders"
    }]
  },
  "samples": [
    {"listenerId": "web", "host": "app.example.org", "path": "/api/items", "peerIp": "192.0.2.1"},
    {"listenerId": "web", "host": "app.example.org", "path": "/api/items", "peerIp": "198.51.100.1"}
  ]
}
```

对照请求只传一次完整配置。每批 1 至 32 个样例，每个样例的紧凑 JSON 不超过 32768 字节，整个请求体受管理端 8 MiB 限制。请勿在样例中嵌套配置、令牌、业务正文或其他附加字段。

## 三、解读每一条结果

对照响应含 `baseRevision` 和 `results`。每项有 `before`、`after` 两个匹配结果、布尔值 `changed` 及变化提示 `changes`。判定包含命中与分支结果、监听器和引用资源的配置差异。同名服务换节点、策略调整限额、重定向的查询部分变化也会提醒。单独修改备注不会触发提醒。提示针对需要复核的配置范围，实际请求结果还受运行状态影响。变化提示只用于阅读，自动化应读取结构化结果。

| 匹配字段 | 含义 |
|---|---|
| `routeId`、`action`、`target`、`path`、`reasons` | 保留单次试算含义。路径只含改写后的路径部分。重定向目标隐去查询和片段，状态码放在 `redirectCode`。命中仍可能被拒绝 |
| `peerSource` | `direct` 使用直连，`forwarded` 使用可信转发链，`invalid` 为转发头错误，`unknown` 表示未提供对端或未进入来源判断 |
| `policyIds` | 命中路由绑定的策略 ID，按配置顺序排列。请求短路时可能没有执行其中的检查 |
| `branches` | 各分支的 `serviceId`、`percent`、`outcome`、可选 `status`、有序说明 `reasons` 和需额外验证的 `onlineChecks`。没有固定目标服务时 ID 为空 |
| `canaryServiceId`、`canaryPercent` | 灰度代理仍以主服务为 `target`，另列灰度服务与比例。两条分支依次为主、灰度，不随机抽样。100% 灰度保留零占比主分支供核对 |
| `affinity` | 仅命中启用稳定灰度或节点保持的路由时返回。含 `source` 和布尔值 `sticky`。单次结果、对照的 `before` 与 `after` 各按对应配置判断 |
| `affinity.candidateServiceId` | 仅当 `source=clientIp`、已启用灰度、样例来源确定且通过主服务来源限制时提供。值为本来源对应的主服务或灰度服务 ID |
| `aggregate` | 仅命中只读聚合时返回。包含生效的 `timeoutMs` 和按配置顺序列出的 `sources`，每项含 `name`、`serviceId`、`path`、`required` 和只读的 `access` |

例如[稳定灰度样例](../03-config/06-affinity.md)以 `orders` 为路由 ID、灰度比例为 10%、`peerIp` 为 `192.0.2.5`。结果中 `target` 为 `stable`，另有以下字段。

```json
{"affinity":{"source":"clientIp","sticky":false,"candidateServiceId":"trial"}}
```

按 `candidateServiceId` 找到 `branches` 中同名的 `serviceId`。如果灰度服务或后续策略拒绝，候选仍为 `trial`，实际请求不会改投主服务。若缺少 `peerIp`、可信代理链错误或主服务拒绝来源，则省略候选字段。无灰度或按 `consumer` 保持节点时也没有候选字段。试算不验证真实调用方密钥，也不预测上游节点。请勿在样例中填入凭据。

匹配后先解析来源。普通代理始终检查主服务，灰度分支还要检查灰度服务。聚合检查所有源，含可选源。接着依次检查路由策略来源、限速、请求大小和跨域预检。预检成功会在鉴权、插件和上游之前结束。普通跨域请求缺少允许来源响应头时，浏览器可能禁止读取响应，网关仍可能正常转发。四层只检查直连来源与服务，不产生 HTTP 状态码。

| `outcome` | 离线可得的结论 |
|---|---|
| `noMatch` | 监听器缺失或没有匹配路由。已有 HTTP 监听器且路由未命中时附 404 |
| `unknown` | 缺少直接连接 IP，无法确定可信代理解析或来源规则结果。补充 `peerIp` 后重试 |
| `deny` | 发现本地拒绝条件，例如来源拒绝、可信代理缺少有效转发链、声明长度超限或跨域预检拒绝 |
| `preflight` | 跨域预检在本地完成，预期 204 |
| `redirect` | 按重定向动作返回相应状态码 |
| `pass` | 已通过可离线推导的检查，继续处理代理、静态站点、聚合或模型请求。无预设的上游响应码 |

`status` 是静态条件下预计的本地 HTTP 状态，管理接口成功时仍返回 200。在线步骤可能更早拒绝。试算不判断端口与 TLS 握手、实际正文、实时额度、认证结果、外部插件、模型选择、节点健康、文件存在性或上游响应。业务发布前另行核对这些条件。

## 四、核对聚合源的访问范围

将[目录和公告示例](../03-config/07-aggregate.md)作为 `config`，把下面的样例与它放在同一对象，提交给 `POST /admin/v1/simulate`。对照两版时，将样例放入 `samples`。

```json
{"listenerId":"web","host":"shop.example.org","path":"/home","peerIp":"192.0.2.10"}
```

命中后 `action=aggregate`、`target=""`，`branches` 只有一项，`serviceId=""`、`percent=100`。分支给出一次父请求的结果，不能据此分配各源的流量。并行源在匹配结果的顶层另列，以下仅摘录该字段。

```json
{
  "aggregate": {
    "timeoutMs":1000,
    "sources":[
      {"name":"catalog","serviceId":"catalog-api","path":"/v1/catalog","required":true,"access":"allow"},
      {"name":"notice","serviceId":"notice-api","path":"/current","required":false,"access":"deny"}
    ]
  }
}
```

| 调整样例 | 公告源 `access` | 父分支结果 |
|---|---|---|
| 保留 `192.0.2.10` | `deny` | `deny`、403。即使公告可选，实际请求也不会读取目录 |
| 省略 `peerIp` | `unknown` | `unknown`，需补充可信来源 |
| 改成 `127.0.0.1` | `allow` | `pass`，业务认证、并发余量、上游响应仍须在线核验 |
| 使用 `127.0.0.1`，路径改为 `/home?` | `allow` | `deny`、400。聚合 GET 不接受查询串，即使为空 |

`access` 只表示对应服务的来源名单判断。未限制来源的目录源始终为 `allow`。有名单时，来源缺失或可信代理链无效会显示 `unknown`，可信代理链错误仍按父分支的 400 或 431 处理。服务来源通过后，试算还能从聚合 GET 的 `query`、路径和请求头识别不允许的查询、声明长度、分块、尾部、升级、范围或条件请求。样例不接收正文。合法预检沿用原流程。

批量对照时，单独调整任一源的服务许可、节点或限额，即使 `before` 与 `after` 内容相同，也可能出现 `changed=true`。试算不检查本机管理端口，仍须预览配置。将试算结果转回草案时不要带入 `access`。

## 五、异常处理

- 401 或 403 时核对管理会话和读取权限。访问密钥仅有 `metrics:read` 无法试算。
- 对照接口遇到版本不一致、运行版本未激活时返回 409。刷新基线后重新核对，未激活时可单独试算候选配置。发布时仍需携带正确的基线版本。
- 单例指定不存在的监听器、批量某个样例两侧都找不到监听器、配置或样例无效返回 422。批量有错误时整批失败，样例错误从第 1 项起编号。只在一侧缺少监听器时正常返回该侧 `noMatch`。
- 请求体超过管理端上限返回 413。减少样例数量再提交，避免重复附带完整配置。

可从[控制台样例说明](../11-hosts/04-simulation.md)了解样例导入、导出和保留范围。
