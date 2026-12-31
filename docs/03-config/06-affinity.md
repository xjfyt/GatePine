# 稳定灰度与节点保持

> **对应代码**
> - `src/model.rs`、`src/routing/validation.rs`、`src/policy/validate.rs` — 路由字段、灰度比例与调用方策略校验
> - `src/acl/trusted.rs`、`src/web.rs`、`src/policy.rs` — 来源解析、服务选择与业务鉴权
> - `src/affinity.rs`、`src/pool.rs`、`src/proxy.rs` — 分组、加权选点与重试
> - `src/routing/simulation/decisions.rs` — 试算候选服务
> - `src/affinity/tests.rs`、`src/routing/simulation/affinity_tests.rs` — 固定分组样例与试算场景
>
> **维护提示** — 修改来源判定、调用方身份、分组规则、节点身份、重试或试算输出时，核对固定样例及回退步骤
> **最后验证** — 2027-01-01，macOS ARM64 回环核对来源分组、调用方轮换、排空重试与试算，Chromium 检查三种窗口宽度。实流、故障切换和性能测量范围见[工程进度](../../PROGRESS.md)

## 一、先选服务，再选节点

灰度决定请求进入哪个服务。节点保持让同一来源在选定服务中优先访问同一节点。两项都按路由启用，可以独立使用。只支持 HTTP 或 HTTPS 监听器上的 `action=proxy`，回源协议可用 `http`、`https` 或 `h2c`。静态站点、重定向、AI 专用路由、TCP、UDP 和 TLS 透传均不支持这两项功能。

| 需求 | `routes[].affinity` 的值 | 灰度比例 | 服务内选点 |
|---|---|---|---|
| 沿用默认行为 | 省略或 `null` | 关闭，或每个请求独立抽样 | 平滑加权轮询 |
| 按来源 IP 稳定访问同一版本 | `{"source":"clientIp"}` | 1 至 100 | 平滑加权轮询 |
| 同一来源 IP 优先访问同一节点 | `{"source":"clientIp","sticky":true}` | 关闭，或 1 至 100 | 在选定服务中按来源 IP 保持节点 |
| 同一调用方换网或轮换密钥后仍优先访问同一节点 | `{"source":"consumer","sticky":true}` | 关闭，或 100 | 在选定服务中按已认证调用方保持节点 |

`affinity` 对象必须有 `source`，区分大小写。`sticky` 为布尔值，默认 `false`。读取配置时，关闭的 `affinity` 整项省略，启用时会补全 `sticky`。未知字段、只填空对象、没有灰度且未启用节点保持均无法通过校验。

启用灰度需一并指定 `canaryServiceId` 和整数 `canaryPercent`，灰度服务必须与主服务不同。停用时同时移除这两个字段，或分别设为空字符串和 0。准备发布时保留[完整配置](./01-configuration.md)中的其他资源。

## 二、用两个来源试算灰度

下例是可提交给 `POST /admin/v1/simulate` 的完整请求。使用任意管理角色的登录会话，或具有 `config:read` 的管理访问密钥。只做离线判断，不需要监听端口空闲或上游进程在线。

```json
{
  "config": {
    "listeners": [
      {"id":"web","bind":"127.0.0.1","port":18080,"protocol":"http"}
    ],
    "services": [
      {"id":"stable","protocol":"http","endpoints":[
        {"host":"127.0.0.1","port":28080},
        {"host":"127.0.0.1","port":28081}
      ]},
      {"id":"trial","protocol":"http","endpoints":[
        {"host":"127.0.0.1","port":28082}
      ]}
    ],
    "routes": [{
      "id":"orders","listenerId":"web","host":"orders.example.org",
      "pathPrefix":"/","action":"proxy","serviceId":"stable",
      "canaryServiceId":"trial","canaryPercent":10,
      "affinity":{"source":"clientIp"},"requestId":true
    }]
  },
  "listenerId":"web",
  "host":"orders.example.org",
  "path":"/items",
  "peerIp":"192.0.2.5"
}
```

保持路由 ID 为 `orders`，替换 `peerIp` 和灰度比例。以下是预期的 `affinity.candidateServiceId`。两条分支始终按主服务、灰度服务排列，`target` 始终为 `stable`。

| `peerIp` | 灰度 10% | 灰度 12% | 回到 10% |
|---|---|---|---|
| `192.0.2.5` | `trial` | `trial` | `trial` |
| `192.0.2.9` | `stable` | `trial` | `stable` |
| 省略 | 无候选字段 | 无候选字段 | 无候选字段 |

也可把上例保存为 `orders-sample.json`，在终端运行以下命令生成一份[批量对照](../10-developer-api/05-simulation.md)请求体。示例将当前版本设为 0，只适用于未发布过配置的隔离实例。使用其他实例时应读取实际版本，并用完整配置合并变更。

```bash
jq '(. | del(.config)) as $sample |
  {baseRevision: 0, config, samples: [
    $sample,
    ($sample | .peerIp = "192.0.2.9"),
    ($sample | del(.peerIp))
  ]}' orders-sample.json
```

将输出交给 `POST /admin/v1/simulate/compare`。在空白实例上，`results[]` 的 `before` 为未命中，`after` 按表格从上到下排列。调高草案比例后可以再次对照，整个过程不必发布配置。

同一路由 ID 和同一来源对应固定的分组。只提高比例会新增灰度来源，已在灰度组的来源继续访问灰度服务。重启、发布或调整备注不改变分组。更改路由 ID、来源地址或可信代理配置可能改变分组。IPv4 映射地址按 IPv4 处理。

**比例针对来源分组。** 同一公司共用出口 IP 的客户端会集中在同一组，少数高频来源可以显著改变请求量占比。来源解析沿用[可信代理配置](./01-configuration.md)。`peerIp` 表示直连对端。仅在该对端可信时才解析 `X-Forwarded-For`。实际请求的直连对端取自连接，来源 IP 不应当作业务凭据。

主服务的来源限制始终先检查。即使是 100% 灰度，主服务拒绝时也直接返回 403。选中灰度后还要检查灰度服务自身的来源规则。该分支拒绝不会改投主服务。阅读[试算结果](../10-developer-api/05-simulation.md)时，把候选服务与对应分支的 `outcome` 和 `onlineChecks` 一起核对。

## 三、按业务调用方保持节点

多个业务方共用出口时，可改用已认证的调用方区分。沿用上例，在 `config` 内用以下两个数组替换示例路由并加入策略，保留原监听器和服务。两把密钥供同一调用方轮换，示例只写环境变量名。

```json
{
  "policies": [{
    "id":"users",
    "consumers":[{"id":"orchid","keyEnvs":["GATEPINE_KEY_ORCHID_A","GATEPINE_KEY_ORCHID_B"]}]
  }],
  "routes": [{
    "id":"orders","listenerId":"web","host":"orders.example.org",
    "pathPrefix":"/","action":"proxy","serviceId":"stable","policyIds":["users"],
    "affinity":{"source":"consumer","sticky":true},"requestId":true
  }]
}
```

1. 在隔离实例的启动环境中准备该调用方的有效业务密钥。按[业务调用方配置](./01-configuration.md)发送单个 `X-API-Key`。管理访问密钥、SSO、单个 `apiKeyEnv` 或插件返回值均不能提供这里的调用方身份。
2. 必须绑定恰好一项含非空 `consumers` 的内置策略。服务选择和服务来源检查发生在调用方认证前，因此 `consumer` 仅允许无灰度或 100% 切换。若需要按比例分流，可选 `clientIp`。合法的本地跨域预检可以提前结束，不要求提供调用方密钥。
3. 节点选择使用路由 ID、策略 ID 和调用方 ID。保持这三个 ID 不变时，轮换同一调用方的密钥不改变节点偏好。试算不验证真实凭据，也不推算调用方的节点。用实际请求的关联标识、配置版本、服务和上游记录核对结果。

## 四、节点变动与撤回

开启 `sticky` 后，网关按服务、协议、配置的主机与端口识别节点，在可用主节点间按权重确定偏好顺序。节点数组重排不改变顺序。增删节点、调权、主备切换、故障和[排空](../04-modules/05-maintenance.md)都可能改变实际选点。域名解析更新后，即使配置节点没变，实际连接的服务器也可能变化。

网关不签发保持会话的 Cookie，也不保存按客户端增长的会话表。每次选点的计算量随节点数增加。少数热门来源可能让负载集中在一个节点，重要状态应由业务服务自行保存。符合重试条件的请求只在原服务内重新选点。已开始传输的 SSE、gRPC 流和 WebSocket 隧道继续使用原连接。

| 操作 | 同一份候选配置中需要修改的字段 |
|---|---|
| 恢复按请求随机灰度和节点轮询 | 移除 `affinity`，保留灰度服务和比例 |
| 结束灰度，保留节点偏好 | 同时移除 `canaryServiceId` 和 `canaryPercent`，保留有效的 `affinity` 且设为 `sticky=true` |
| 全部回到主服务并恢复轮询 | 同时移除 `affinity` 和两个灰度字段。保留原有访问策略 |
| 停用最后一组业务调用方 | 同步移除或替换 `source=consumer` 的保持设置，先核对替代鉴权或停用路由 |

按[管理接口](../10-developer-api/01-management-api.md)先对照样例、预览，再使用有发布权限的管理身份提交完整配置。使用访问密钥发布和回滚时需要 `config:write`。遇到 422 时检查字段组合、策略和服务引用，遇到 409 时先区分操作标识重复和基线过期。降级到不识别该字段的旧程序前，先发布移除 `affinity` 的兼容配置，并按[恢复手册](../05-maintenance/07-recovery.md)保留可恢复的备份。
