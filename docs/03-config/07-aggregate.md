# 只读 JSON 接口聚合

> **对应代码**
> - `src/model.rs`、`src/routing/validation/aggregate.rs`、`src/runtime.rs` — 路由、服务许可和端口检查
> - `src/web.rs`、`src/policy.rs`、`src/aggregate.rs` — 来源、授权、并行读取与父响应
> - `src/aggregate/source.rs`、`src/aggregate/payload.rs` — 子响应类型、字节数与 JSON 校验
> - `scripts/check-aggregate.py` — 配置示例、管理契约与隔离回环请求
>
> **维护提示** — 调整聚合字段、服务许可、请求限制、结果分类或资源上限时同步核对试算和 OpenAPI
> **最后验证** — 2027-01-01，macOS ARM64 核对 OpenAPI 与运行结果。两种平台的取消和容量验证见[聚合验收](../05-maintenance/18-aggregate.md)

## 一、合并目录和公告

商店首页需要商品目录，公告暂缺时仍可展示目录。将 `GET /home` 设为父路由，给目录和公告各取一个源名称。两次读取并行进行，调用方只发一次请求。客户端读取 `complete` 判断数据是否齐全。

只选用能向该路由所有获准调用方公开的完整 JSON。网关直接访问配置指定的服务和路径，不会执行其他路由上的认证、改写或过滤。需要按用户传递上游凭据、裁剪字段或顺序调用的接口，应由业务服务处理。

下面是空白隔离实例的完整 `config`。示例中公告服务只允许回环来源。已有实例先通过[管理 API](../10-developer-api/01-management-api.md)读取当前快照，再合并所需资源。直接发布这份示例会替换原配置。

```json
{
  "listeners": [
    {"id":"web","bind":"127.0.0.1","port":18080,"protocol":"http"}
  ],
  "services": [
    {
      "id":"catalog-api","protocol":"http","aggregatePaths":["/v1/catalog"],
      "endpoints":[{"host":"127.0.0.1","port":28080}]
    },
    {
      "id":"notice-api","protocol":"http","aggregatePaths":["/current"],
      "allowIps":["127.0.0.1"],
      "endpoints":[{"host":"127.0.0.1","port":28081}]
    }
  ],
  "policies": [
    {"id":"shop-read","apiKeyEnv":"GATEPINE_KEY_SHOP_READ"}
  ],
  "routes": [{
    "id":"shop-home","listenerId":"web","host":"shop.example.org",
    "pathPrefix":"/home","exactPath":true,"methods":["GET"],
    "action":"aggregate","policyIds":["shop-read"],"requestId":true,
    "aggregate":{"sources":[
      {"name":"catalog","serviceId":"catalog-api","path":"/v1/catalog"},
      {"name":"notice","serviceId":"notice-api","path":"/current","required":false}
    ]}
  }]
}
```

在已准备好本地调试二进制和 CI 所用 PyYAML、jsonschema 的开发环境中，可从仓库根目录运行以下命令。脚本读取本页示例，分配临时目录、回环端口和临时凭据，启动两个测试上游与一个隔离网关，校验管理接口和下文前三种业务响应，结束后释放实例。

```bash
python3 -B scripts/check-aggregate.py --binary target/debug/gatepine
```

## 二、填写与校验

先在服务上授权具体路径，再在路由上选择源。同一服务的不同路径可以分别作为源。许可清单不限制普通代理，也不会自动新建路由。

| 范围 | 规则 |
|---|---|
| 服务的 `aggregatePaths` | 默认空数组，读取时省略。最多 16 条不同的精确路径。只要列表非空，该服务就须符合下述节点和协议限制 |
| 父路由 | HTTP 或 HTTPS 监听，`action=aggregate`。配置不带端口的精确 ASCII 域名或 IP，禁止通配。必须设置 `exactPath=true`、`methods=["GET"]` 和 `pathPrefix` |
| 路由的 `aggregate` | 仅此动作必填，必须是对象，禁止显式 `null`。其他动作省略此字段 |
| `aggregate.timeoutMs` | 整数 50 至 5000 毫秒，省略使用 1000。含授权、读取、校验和组装，从父请求开始计算 |
| `aggregate.sources` | 2 至 4 个源，至少一个必需。源名称不可重复，`serviceId` 与 `path` 组成的二元组也不可重复 |
| 源的 `name` | 匹配 `^[a-z][a-z0-9_]{0,31}$`，作为结果对象中的键 |
| 源的 `serviceId`、`path` | 引用已存在的服务和该服务明确授权的路径，路径逐项精确匹配 |
| 源的 `required` | 默认 `true`。设为 `false` 可容忍该源取数失败，所有源仍须通过来源检查 |

配置中的入口路径和源路径均以单个 `/` 开始，最长 256 字节。允许根路径 `/`。各段只能使用 ASCII 字母、数字及 `-._~`，禁止空段、单独的 `.` 或 `..`、尾斜杠、百分号编码、查询串和片段。不可使用模板或完整 URL。

1. 服务只能使用 `http` 或 `https`，保持 `llm=false`、`preserveHost=false`、`retries=0` 并省略 `hostHeader`，使用[目标节点模式](./01-configuration.md)。节点填写固定单播 IP，IPv6 节点地址不带方括号。HTTPS 还需设置与证书匹配的 `serverName` 并确保信任链有效。
2. 源端口必须避开管理端口及所有 HTTP、HTTPS、TCP 和 TLS 透传监听端口，即使地址不同。UDP 监听不占用此限制。另行检查外部转发、容器端口映射和出口规则，避免子请求绕回网关。
3. 父路由不得设置非空 `headers`、`query`、单一 `serviceId`、路径改写、剥离前缀、灰度、节点保持、静态目录、SPA、重定向或 AI 部署。`idleSeconds` 保持 0。
4. 通过 `policyIds` 绑定非空 `apiKeyEnv` 或 `consumers`，可叠加来源、限速、跨域和[本机授权插件](../04-modules/04-extensions.md)。插件有效超时必须小于父时限。插件超时省略或为 0 时按 500 毫秒检查。插件不能单独承担业务认证。
5. 不允许设置或移除请求头。可按策略设置响应头，但不得改写或移除 `Content-Type`、`Cache-Control`、`Content-Length`、`Content-Encoding`、`Transfer-Encoding`。原有受保护字段规则仍然有效。

## 三、试算和请求

1. 用 `config:read` 对候选配置执行[路由试算](../10-developer-api/05-simulation.md)。样例填写 `listenerId=web`、`host=shop.example.org`、`path=/home`、`peerIp=127.0.0.1`。两源的 `access` 均应为 `allow`。将来源改成 `192.0.2.10`，可选公告源拒绝，整个父请求应为 403。试算不发起上游请求，也不检查实例管理端口。
2. 用同一基线和完整草案预览，核对共享服务的引用、监听冲突和端口许可。确保隔离网关启动环境已提供临时业务密钥，两个 HTTP 测试上游已准备好响应。用 `config:write` 发布后再发起真实业务请求。
3. 如按示例端口单独部署，以下命令从本地环境读取同一临时业务密钥。契约脚本使用自己的动态端口，退出后不会保留测试实例。

```bash
printf 'X-API-Key: %s\n' "${GATEPINE_KEY_SHOP_READ:?请先设置隔离实例的临时业务密钥}" |
  curl --noproxy '*' -i -H @- -H 'Host: shop.example.org' http://127.0.0.1:18080/home
```

网关按可信来源核对全部服务的允许和拒绝名单，任一源拒绝即返回 403，不访问任何源。命中聚合的 GET 只接受已确认结束的空请求体。`Content-Length` 只能省略或为单个 `0`。带查询串（含末尾空 `?`）、分块、尾部声明、升级、范围或 `If-*` 条件的请求返回 400。合法跨域预检沿用本地处理流程。

业务认证、调用方准入与插件授权各按父请求处理一次。剩余时限不足以完成一次插件授权时，网关直接返回 504，不发起授权，也不占用聚合名额。通过后，网关为各源新建空 GET，请求固定路径，使用服务决定的主机信息，声明接受 JSON 和 `identity` 编码。不转交入站请求头、来源、Cookie、密钥或父请求 ID，不跟随重定向。每源只尝试一次，受该服务节点健康、并发和超时限制。父请求的 `requestId` 仍可用于核对业务响应与访问日志。

## 四、按结果处理错误

先检查 HTTP 状态和响应类型。聚合生成的响应固定为 `application/json`，带 `Cache-Control: no-store`，不透传上游响应头。认证、限流、插件拒绝、预检等前置处理沿用原响应，客户端不应假设这些响应有 `data` 或 `errors`。

**完整成功**时返回 200。按源名读取数据，不依赖对象键顺序。

```json
{"complete":true,"data":{"catalog":{"items":[]},"notice":[{"id":"n1"}]},"errors":{}}
```

**仅可选源失败**时仍返回 200。例如公告接口返回无效 JSON，目录仍可用。若[点数插件](../10-developer-api/06-credits.md)按 2xx 扣费，此次也计一次。要求内容完整才算成功时，将各源都设为必需。

```json
{"complete":false,"data":{"catalog":{"items":[]}},"errors":{"notice":"invalid_json"}}
```

**必需源失败**时清空全部数据，列出所有失败源。例如目录上游返回非 200，公告成功，父请求返回 502。

```json
{"complete":false,"data":{},"errors":{"catalog":"upstream"}}
```

多个必需源失败时，按下表从上到下选择首先符合的状态。可选源的错误不改变状态，完成顺序也不影响结果。

| 必需源错误 | 状态 | 检查项 |
|---|---|---|
| `timeout` | 504 | 响应头、正文空闲超时，或取数窗口已结束 |
| `busy`、`unavailable` | 503 | 服务在途名额已满，或没有可用节点 |
| `upstream` | 502 | 连接或读取失败、状态非 200、类型或编码不符合要求、声明或发送尾部字段 |
| `invalid_json` | 502 | JSON 不完整、不是对象或数组、重复键、无效编码或超过结构限制 |
| `too_large` | 502 | 声明长度或实际正文超过 64 KiB |

**网关整体失败**使用保留键 `_gateway`，不提供源数据或上游错误详情。名额已满或停止服务时返回 503，分别标为 `busy` 或 `unavailable`。整体超时返回 504 和 `timeout`，组装失败返回 502 和 `upstream`。例如实例聚合名额已满时返回 503。

```json
{"complete":false,"data":{},"errors":{"_gateway":"busy"}}
```

## 五、核对资源与撤回

每个源只接受 200 和单一 `Content-Type: application/json`，可附 UTF-8 字符集。不得带 `Content-Encoding` 或尾部字段。正文限 64 KiB，必须是一个完整的 UTF-8 JSON 对象或数组。嵌套容器最多 32 层，含根在内最多 4096 个值。同一对象内的键按解码后名称去重，重复即拒绝。数值须在解析器可接受的有限范围内。校验通过的源保留原 JSON 字节。

所有版本共享 16 个聚合名额，满额立即拒绝。四个源合计最多 256 KiB，封装后最多 258 KiB。取数窗口提前 5 毫秒结束，剩余时间用于组装和截止检查。慢客户端下载可能更久，名额随响应数据释放。取消会停止网关继续读取，已到达上游的请求仍可能执行。计数和排查见[管理 API](../10-developer-api/01-management-api.md)与[聚合限额验证](../05-maintenance/18-aggregate.md)。

发布新版本时，在途请求沿用原快照。撤回时先用[控制台](../11-hosts/14-aggregate.md)或管理 API 找出共享服务的所有引用，在同一草案中移除或修改相关路由，随后撤销不再需要的路径许可，再预览、发布并确认排空。也可回滚到启用前的完整版本。旧二进制可能无法读取含新字段的配置和历史，降级前在副本上按[恢复预检](../05-maintenance/07-recovery.md)验证。
