# 为 MCP、Skill 和自动化任务管理访问密钥

> **对应代码**
> - `src/auth/keys.rs`、`src/auth/usage.rs` — 权限范围、签发、轮换、撤销和统计
> - `src/admin.rs` — 按管理操作执行授权
> - `web/src/components/ops/AccessKeys.vue` — 管理入口
> - `scripts/smoke.py`、`scripts/console-smoke.mjs` — 管理接口与浏览器验证
>
> **维护提示** — 调整角色、密钥权限、有效期和统计时同步检查调用示例
> **最后验证** — 2027-01-01，回环核对小时统计和本机 MCP 连接器对 `metrics:read` 和仅有 `config:read` 两类管理访问密钥的响应，验证轮换与撤销

## 一、选择合适的入口

使用管理员账号登录，进入“系统 → 访问密钥”。每个客户端和环境各建一把，例如为测试监控单独创建 `staging-monitor`。MCP、Skill、自动化这三种用途只用于标记和筛选。可在受信任的客户端启动[本机只读 MCP 连接器](./08-mcp.md)，使用 `metrics:read` 查询汇总指标。单独的 Skill 连接器及配置变更工具尚未提供。

业务站点或代理路由使用“访问策略”中的单个业务密钥或[调用方凭据](./01-management-api.md)。按调用方限制请求额度或模型范围时，在策略的 `consumers` 中引用环境变量名，轮换也通过策略发布完成。[AI 业务 API](./03-ai-api.md) 还接受 Bearer 形式的业务密钥。供应商密钥留在网关运行环境中。勿把管理密钥放入网页前端、业务上游、聊天内容或 Skill 指令。

## 二、按任务授权

1. 点击“新建密钥”，设置名称和用途，选择角色上限。控制台默认选择观察者、30 天、仅读取运行指标。可设有效期为 1 至 90 天。
2. 只勾选任务所需的权限。运维人员能选择配置写入，管理员还能选择证书导入。任何密钥都不能创建用户或管理其他密钥。
3. 提交后将只显示一次的值转存到调用方受保护的凭据存储。网关保存摘要，无法在列表中重新显示原值。关闭弹窗后在受控环境中验证身份。
4. 查看密钥详情，核对权限、到期时间、最近使用和认证成功次数。按 ID 查找签发、轮换、撤销及关联发布记录。

| 调用方任务 | 最低角色 | 建议勾选 | 注意事项 |
|---|---|---|---|
| 观察负载、请求延迟和插件排空 | 观察者 | `metrics:read` | 包括近期访问日志、Prometheus 数据、[插件 ID、授权与报告进度](./04-plugins.md)和[本机小时统计](../05-maintenance/12-hourly.md)。当前无法单独授权小时合计或单个插件 |
| 检查路由、导出配置、预览变更 | 观察者 | `config:read` | 可以读取整个实例的后端地址和历史配置 |
| 核对审计记录 | 观察者 | `audit:read` | 包括管理员操作记录 |
| 发布、回滚及查询结果 | 运维人员 | `config:read`、`config:write` | 可更改全实例路由。写权限允许接收发布后的配置及核对这把密钥发起的操作 |
| 运行证书轮换脚本 | 管理员 | `config:read`、`config:write`、`certificates:write` | 导入权限单独授予，不会自动发布 |

直接调用 API 签发时，显式传入 `scopes` 和 `ttlDays`。兼容旧客户端的接口默认值为角色全部可选权限和 90 天。完整字段见[管理 API](./01-management-api.md)。

## 三、验证与轮换

调用方可通过环境注入 `GATEPINE_ACCESS_KEY`。以下示例只访问本机，打印身份标识和角色，远程管理时应使用受信任的 HTTPS 地址。预期用户名为 `token:<密钥 ID>`，响应中没有登录会话的 `draftOwnerId`。认证成功不表示具体操作被授权。

```python
import json
import os
from urllib.request import Request, urlopen

req = Request("http://127.0.0.1:9080/admin/v1/me")
req.add_header("Authorization", "Bearer " + os.environ["GATEPINE_ACCESS_KEY"])
with urlopen(req, timeout=5) as response:
    identity = json.load(response)
    print(identity["username"], identity["role"])
```

发布或回滚时，建议保存本次请求的 `operationId`。若连接中断，用具备 `config:write` 的原密钥调用 `GET /admin/v1/operations/{operationId}`。轮换后密钥 ID 不变，可使用新值核对旧操作。另行签发的密钥即使由同一账号创建，也查不到原密钥的操作。结果为 `unknown` 时请先核对历史，避免自动重发。各状态的处理见[管理 API](./01-management-api.md)第四节。

- 例行更新需要不中断服务时，先创建一把独立密钥并更新客户端。核对新密钥的认证计数后，撤销旧密钥。
- 点击“轮换”并确认后旧值立即失效。新值沿用原 ID、所有者、权限和到期时间，计数清零。需要延长有效期或改变权限时，新建密钥并撤销旧密钥。
- 紧急停用时立即撤销该密钥。账号停用、角色或密码变更以及单点登录绑定变化，也会使该账号签发的密钥失效。认证失败会收到 401，权限不足会收到 403。
- 最近使用与认证次数可帮助排查闲置凭据。该计数约每 5 秒合并写入，查询列表时刷新。异常停机可能丢失尾批。授权范围外的请求也可能通过身份认证，操作是否成功以接口响应和审计为准。
