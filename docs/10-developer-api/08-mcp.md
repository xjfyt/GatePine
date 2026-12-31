# 在本机通过 MCP 查询实例指标

> **对应代码**
> - `scripts/mcp_readonly.py` — MCP stdio 入口、管理查询与按字段汇总
> - `tests/test_mcp_readonly.py` — 协议、受控回环和权限回归
>
> **维护提示** — 修改 MCP 版本、身份范围、指标字段或调用上限时复核
> **最后验证** — 2027-01-01，macOS ARM64 的 Python 3.9、3.12 各通过 11 项隔离回归，含临时网关上的密钥权限、轮换与撤销。Linux x86_64 同样通过 11 项。另以本机测试 CA 校验主机名与信任链。官方 Python MCP SDK 1.30.0 按 2025-11-25 协议完成初始化、列举、四项工具调用与撤销复查

## 一、接入已有客户端

适用于受信任的本机 MCP 客户端，要求 Python 3.9 或更高版本，只用标准库。管理端和业务端可继续使用原镜像。客户端启动脚本后按需查询，关闭客户端或输入流即可退出。无需在网关开启 MCP 端口。

1. 在“系统 → 访问密钥”按[密钥手册](./02-access-keys.md)创建专用密钥。选择用途 MCP、角色观察者，仅勾选 `metrics:read`，按需要缩短有效期。用途是便于管理的标记。密钥本身仍有权通过管理 API 读取近期访问日志和插件明细。
2. 通过客户端的受保护环境变量功能给子进程设置 `GATEPINE_ACCESS_KEY`。仅使用管理访问密钥，不填登录会话、业务凭据或模型厂商密钥。不要把密钥写进配置示例、命令参数、对话或 Skill。将启动权限限制在受信任的本机账号。
3. 按客户端要求配置命令和参数，设置脚本所在工作目录，或使用脚本的绝对路径。以下只演示进程配置片段。Python 的 `-I` 选项隔离用户导入路径，`-B` 禁止写入字节码缓存。

```json
{
  "command": "python3",
  "args": ["-I", "-B", "scripts/mcp_readonly.py", "--admin", "http://127.0.0.1:9080"]
}
```

省略 `--admin` 时与上例相同。填写管理端的协议、主机和可选端口，路径只允许空或 `/`。HTTP 必须使用回环 IP 字面量，例如 `127.0.0.1` 或 `[::1]`。其他主机必须使用受信任的 HTTPS 地址，例如 `https://admin.example.org`。按 Python 的默认信任链校验证书与主机名。连接器直连，不使用环境代理，不跟随重定向，不接受网址内的凭据、查询参数或片段。

若管理证书由内网 CA 签发，可通过受控的进程环境指定 `SSL_CERT_FILE`，值为本机可信 PEM 根证书文件的路径。设置后该文件作为本次 HTTPS 连接的[信任来源](https://docs.python.org/3.9/library/ssl.html#ssl.create_default_context)。保留主机名检查，不要信任来源不明的证书。

4. 连接后应列出四个工具。先调用 `gatepine_overview`，核对 `revision` 和 `ready` 与控制台相符，再尝试询问最近五个分钟桶的请求与收发字节。如果只看到工具名称，尚未验证管理地址和密钥。客户端可逐次确认调用，每次查询会发生一次管理鉴权。示例值和命令仅用于进程配置，不要在普通终端粘贴密钥。

## 二、工具和结果口径

仅支持 [MCP 2025-11-25](https://modelcontextprotocol.io/specification/2025-11-25/basic/lifecycle) 的 stdio 初始化、`ping`、单页 `tools/list` 和 `tools/call`。若客户端提出其他版本，服务端返回自己支持的版本。不支持该版本时客户端应断开。初始化请求需带 `protocolVersion`、`capabilities` 和包含 `name`、`version` 的 `clientInfo`。收到响应后发送 `notifications/initialized`。服务端不接受批处理数组，不声明资源、提示词、任务或网络传输能力。

| 工具 | 参数 | 数据来源与可返回内容 |
|---|---|---|
| `gatepine_overview` | 无 | `GET /admin/v1/metrics` 的版本和就绪状态、进程累计请求与错误、收发字节、活动请求、运行秒数、每秒速率、CPU 百分比和 RSS 字节。另含 `connectionsActive`、`connectionsLimit`、`httpSamples`、`httpP95Ms`。RSS 不可读、CPU 缺基线和 HTTP 无样本时对应值为 `null` |
| `gatepine_traffic` | `minutes` 可省略，默认 5，整数 1 至 60 | 同一接口的 `series` 末尾 N 个 UTC 分钟桶，返回 `minutes`、`requests`、`errors`、`bytesIn`、`bytesOut`。含当前未完整分钟，进程启动前的桶按零填充。请求按结束时间、字节按传输时间记账 |
| `gatepine_llm` | 无 | 同一接口的模型合计。无 `llm` 字段时只返回版本、就绪状态和 `observed=false`。有样本时另有累计请求、错误、活动与峰值流、完成、取消、失败流、输入输出 Token、已知与未知用量样本数、覆盖率、首次有效输出样本数及 P95 毫秒。覆盖率为 0 到 1，无终态时为 `null`。没有完整样本时不能把 Token 零值当成免费调用 |
| `gatepine_plugins` | 无 | `GET /admin/v1/metrics/plugins` 的 `revision`、`enabled`、`evictions`、`configuredIds`、`sampledIds`，以及保留样本的 `inFlight`、`reportPending`、`reportFailed` 合计。`removedWithPending` 统计未配置、仍占用授权位或报告槽的插件标识数，不返回具体标识 |

前三个工具均返回 `revision` 和 `ready`，累计值可跨版本。插件查询只有版本，没有就绪状态。先核对同版本运行概览为已就绪，版本变了就重新读取。插件样本会被淘汰，两项占用可能重叠。单次归零不能直接判断旧进程可停或费用已结清，按[换版手册](../06-build/02-plugins.md)核对。更多口径见[管理 API](./01-management-api.md)。

例如，初始化完成后客户端可发送如下单行请求。成功结果同时提供 `structuredContent` 与序列化为 JSON 的文本。业务数据只包含固定字段的数字、布尔值和空值，地址、域名、日志、正文和自由文本均被排除。

```json
{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"gatepine_traffic","arguments":{"minutes":5}}}
```

## 三、限制和故障处理

每个连接器只接受一项正在执行的指标查询。单行 UTF-8 JSON 上限 64 KiB，标识为有符号 64 位整数或至多 128 个 UTF-8 字节的字符串。管理响应正文最多 4 MiB，单次查询限时 5 秒。每次查询使用短时子进程，完成后释放完整响应数据。输入关闭时等待当前操作的原剩余时间。发送 `notifications/cancelled` 并指定匹配的 `requestId` 可结束在途查询，已送达的结果仍可能与取消交错。

| 现象 | 处理方式 |
|---|---|
| 进程以 2 退出 | 核对管理地址格式、命令参数和密钥环境变量。密钥应是 GatePine 签发的 `gp_t_` 前缀加 64 位小写十六进制字符 |
| JSON-RPC `-32002`、`-32601`、`-32602` | 依次核对初始化通知、支持的方法名、工具名与参数对象结构。无效 JSON、重复键和非法编码为 `-32700`，无效请求或超长行为 `-32600` |
| `invalid_arguments`、`busy` | 移除未声明字段，核对时间范围。前一请求仍在进行时先等待或取消 |
| `unauthorized`、`forbidden` | 401 时核对密钥是否到期、已轮换或被撤销。403 时核对 `metrics:read`。更换环境变量后重启本机连接器 |
| `incompatible_response`、`response_too_large` | 核对接口版本、404、字段或响应大小。大型实例可单独使用 [Prometheus](../05-maintenance/13-prometheus.md) |
| `timeout`、`unavailable` | 核对管理地址、证书、连接与实例负载，连接器不自动重试或转发错误正文 |

表中的英文分类在工具结果中以 `isError=true` 和单个文本项返回。控制台和管理 API 仍是查看具体服务与请求的入口。高频抓取请使用独立采集器。

## 四、隔离验证

在仓库根目录运行。协议和字段用例仅使用本机临时服务，提供网关二进制后额外验证真实管理密钥的范围、轮换与撤销。关闭或删除本机连接器后，撤销其专用密钥。边界与依据见[只读连接器设计](../09-archive/specs/2027-01-01-mcp.md)。

```bash
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" \
  python3 -B -m unittest discover -s tests -p test_mcp_readonly.py
```
