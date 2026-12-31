# 接入 AI 网关

> **对应代码**
> - `src/model.rs`、`src/ai/validation.rs` — 模型部署和跨资源校验
> - `src/web.rs`、`src/policy.rs`、`src/ai/request.rs` — 入口鉴权、请求限制和供应商凭据
> - `src/ai.rs`、`src/ai/stats.rs`、`src/llm.rs` — 选择部署、限制配额和统计用量
> - `src/ai/adapters.rs`、`web/src/components/ai/presets.ts` — 协议适配和控制台预设
> - `examples/ai-loopback.json`、`scripts/smoke.py` — 单路由、单部署回环示例和演示进程管理
>
> **维护提示** — 调整供应商适配、密钥约束、调度规则、资源上限或用量统计时同步核对
> **最后验证** — 2026-12-31（本机配置与实现核对，未连接商业模型供应商）

## 一、选择接入方式

普通网站、API 和四层代理沿用[原有配置](./01-configuration.md)。如果应用直接使用供应商原生协议，只需要观察返回的用量，可在 `proxy` 路由的上游服务开启 `llm`。需要在多个供应商之间分流、对外固定模型名或集中注入上游凭据时，在 HTTP(S) 监听器上单独创建 `action: "ai"` 路由。

[回环示例](../../examples/ai-loopback.json)在 `/ai` 下提供接口。调用方使用的模型名始终是 `chat`。部署 `demo-chat` 将它映射为服务 `demo-origin` 上的 `demo-chat-v1`。换模型时保持别名和入口路径不变，应用即可沿用原配置。

| 客户端调用 | 行为 |
|---|---|
| `GET /ai/v1/models` | 列出当前路由对该来源开放的模型别名，用于核对配置。网关在本地生成列表，上游可用性需另行验证 |
| `POST /ai/v1/chat/completions` | 按 JSON 正文的 `model` 选择部署。普通请求返回 JSON，`stream: true` 使用 SSE |
| `POST /ai/v1/embeddings` | 选择 `openai` 协议的部署。需确认后端模型支持向量化 |

如果 `pathPrefix` 为 `/`，客户端直接使用 `/v1/...`。客户端库自动补全接口名时，示例的基础地址填 `http://127.0.0.1:18081/ai/v1`。不要追加查询参数。POST 使用未压缩的 `application/json`。

## 二、配置入口和部署

先准备服务、策略和路由，最后在“AI 网关”中绑定部署。使用供应商预设时也可在创建部署时一并创建服务。所有引用需在同一份草案中齐全后再预览。

1. 在“上游服务”中创建 `http` 或 `https` 服务，关闭 `preserveHost` 并留空 `serverName`。除回环测试外，使用 HTTPS、单一节点和供应商密钥。按实际客户端来源设置服务的 IP 名单。
2. 在“访问策略”中创建含 `apiKeyEnv` 的客户端鉴权策略，可同时设置每秒速率、正文大小和来源限制。多个路由共用同一策略 ID 时，共享该策略的速率窗口。
3. 在“路由规则”中选择 HTTP(S) 监听器、域名和路径前缀，选择“AI 网关”动作并绑定上述策略。需要同时提供模型列表和推理接口时，允许 GET 和 POST。路由的 `serviceId`、`query`、`mount`、`redirect`、`rewritePrefix` 留空，关闭 `stripPrefix` 和 `spa`。
4. 为该路由建立至少一个部署。在同一路由上复用同一别名可配置多组目标。移除最后一个部署时同时移除该 AI 路由，或先绑定替代部署。

配置的根字段 `aiTargets` 最多容纳 512 个部署。没有部署时可省略该字段。**发布会替换完整配置**，已有实例须先读取现行配置并保留其他资源，尤其注意保留传统站点和端口转发。

| `aiTargets[]` 字段 | 取值与含义 |
|---|---|
| `id`、`routeId`、`serviceId` | 分别对应唯一部署标识、AI 路由和上游服务。部署标识沿用普通资源 ID 规则 |
| `alias`、`model` | 对外别名和上游真实模型名，各 1 至 128 个 ASCII 字母、数字或 `._:/-`。禁用 `..`、空路径段和单独的点段。Gemini 上游模型名不含 `/` 或 `:` |
| `provider` | 填写所用的协议适配器 `openai`、`anthropic` 或 `gemini` |
| `basePath` | 省略或空串使用协议默认前缀。自定义时填写规范绝对路径，最长 1024 字节。除 `/` 外不能以斜杠结尾。填 `/` 表示不加前缀 |
| `keyEnv` | 供应商密钥的环境变量名。只有全部节点都直接填写回环 IP 时才可省略，主机名 `localhost` 不符合此条件 |
| `priority` | 0 至 1000，默认 0，数值较小的部署先选。此处与 HTTP 路由匹配优先级的方向不同 |
| `weight` | 同优先级的相对权重，范围 0 至 1000。省略或 0 作为 1，不能用权重 0 停用部署 |
| `maxConcurrency` | 单部署最大在途请求数，范围 0 至 1024。省略或 0 使用 32 |
| `rpm` | 每分钟请求数上限，范围 0 至 1,000,000。省略或 0 关闭该项限制 |

## 三、分开管理调用方与供应商凭据

配置、版本记录和示例只填写环境变量名。在启动网关的进程环境中注入值。变更进程环境后需要重新启动实例。对外提供推理服务时使用 HTTPS 入口，保护调用方的凭据与请求内容。

| 用途 | 配置与传递方式 |
|---|---|
| 客户端调用网关 | 策略的 `apiKeyEnv` 例如 `GATEPINE_KEY_DEMO`。客户端在 `Authorization: Bearer …` 和 `X-API-Key` 中任选一种，每个请求只发送一次 |
| 网关调用供应商 | 部署的 `keyEnv` 例如 `GATEPINE_AI_CHAT`。另设同名加 `_ORIGIN` 的环境变量，值必须精确匹配网关配置的协议、节点与端口 |
| 管理配置与统计 | 使用独立的管理会话或[管理访问密钥](../10-developer-api/02-access-keys.md)。预览与读取配置需要 `config:read`，发布与回滚需要 `config:write`，读取统计需要 `metrics:read` |

例如，节点是 `models.example.org` 的 443 端口，协议为 `https`。配置 `keyEnv` 为 `GATEPINE_AI_CHAT`，由运行环境注入该名称对应的密钥，并设置 `GATEPINE_AI_CHAT_ORIGIN=https://models.example.org:443`。端口即使是默认值也要保留，结尾不加斜杠或路径。IPv6 地址使用方括号。每个带凭据的服务只能有一个节点。多个主机分别建服务和部署，分别绑定凭据与地址。

`keyEnv` 以 `GATEPINE_AI_` 开头，后缀仅允许大写字母、数字与下划线，名称总长不超过 128 字节。密钥值须为 1 至 8192 个非空白 ASCII 可见字符。预览校验配置关系，实际转发时才检查进程中的凭据。调用方的认证头和自定义头不会直接传给供应商。不要在策略、备注、发布原因中写入密钥正文。

## 四、按协议选择上游

客户端统一使用前述接口。供应商的 API 基础路径放在部署上，主机名和端口放在服务上。选择协议时需要同时核对模型支持的任务、请求参数和响应格式。

| `provider` | 聊天请求默认路径 | 供应商认证头 |
|---|---|---|
| `openai` | `/v1/chat/completions` | `Authorization: Bearer …` |
| `anthropic` | `/v1/messages` | `x-api-key`，附加 `anthropic-version: 2023-06-01` |
| `gemini` | `/v1beta/models/{model}:generateContent`，流式使用 `streamGenerateContent?alt=sse` | `x-goog-api-key` |

例如，兼容服务的完整聊天路径为 `/compatible/v1/chat/completions` 时，选 `openai` 并将 `basePath` 设为 `/compatible/v1`。不要再填写 `/chat/completions`。向量请求在同一前缀后拼接 `/embeddings`。需要其他私有协议或自定义认证头时，先核对现有适配器是否适用。

控制台提供 DeepSeek、阿里云百炼、火山方舟、智谱 GLM、Kimi、OpenAI、Anthropic、Google Gemini、Mistral 和 Groq 预设。选择后请核对地区、工作空间、模型或推理接入点名称、地址和凭据绑定。预设只用于填写常见参数，具体模型的可用性以实际调用为准。

同一别名的多个部署应支持相同的输入格式。切换供应商前先单独验证模型参数。若供应商不接受同样的参数，请分配不同别名。

- `openai` 保留推理参数，将请求的 `model` 替换为部署模型名。不能在 JSON 正文中指定 `api_key`、`base_url`、`headers` 等连接设置。响应按兼容协议筛选字段。需要统计流式用量且上游支持时，请在请求正文中附加 `"stream_options": {"include_usage": true}`，网关不会强制添加该参数。
- `anthropic` 将开头的 `system` 和 `developer` 消息转为系统指令，支持用户文本、HTTPS 图片地址、部分 Base64 内嵌图片和函数工具。只支持单个候选结果。输出上限使用 `max_tokens` 或 `max_completion_tokens`，两者不能同时指定，都省略时取 4096。
- `gemini` 支持单个候选结果、前置系统指令、用户消息中的内嵌图片和 WAV 或 MP3 音频、函数工具，以及非严格模式的 JSON Schema。图片只接受内嵌数据，不支持远程地址。多轮工具调用需原样保留工具项里的 `extra_content.google.thought_signature`。返回文本或工具调用，输出 Token 包括供应商报告的思考用量。

以上工具支持指转换函数定义、调用和结果，实际执行由业务应用负责。

## 五、在独立进程验证示例

### 1、预览、试算、发布和请求

以下命令从仓库根目录运行，需要 Python 3 和已构建的 `target/release/gatepine`。脚本使用临时目录和回环端口，将示例中的两个端口替换为空闲端口，并在进程内生成临时账号与客户端凭据。模拟服务只接受上游模型名 `demo-chat-v1`，并返回固定的测试用量。脚本结束时停止进程并释放临时目录，无需连接外部模型。

```bash
python3 -B - <<'PYTHON'
import contextlib, http.client, http.server, json, pathlib, secrets, tempfile
from scripts.smoke import LOCAL, fixture_ports, gateway, random_password, running_server

class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert self.path == "/v1/chat/completions"
        assert req["model"] == "demo-chat-v1"
        assert not self.headers.get("Authorization") and not self.headers.get("X-API-Key")
        data = json.dumps({
            "id": "demo", "object": "chat.completion", "created": 1, "model": req["model"],
            "choices": [{"index": 0, "message": {"role": "assistant", "content": "ok"},
                         "finish_reason": "stop"}],
            "usage": {"prompt_tokens": 3, "completion_tokens": 1, "total_tokens": 4}
        }).encode()
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

with contextlib.ExitStack() as stack:
    origin = running_server(stack, http.server.ThreadingHTTPServer, Origin)
    ports = fixture_ports()
    folder = stack.enter_context(tempfile.TemporaryDirectory())
    key = secrets.token_urlsafe(32)
    guest = stack.enter_context(gateway("target/release/gatepine", folder, ports["admin"],
                                       False, extra_env={"GATEPINE_KEY_DEMO": key}))
    admin = guest.session("demo", random_password(), "admin", bootstrap=True)
    cfg = json.loads(pathlib.Path("examples/ai-loopback.json").read_text(encoding="utf-8"))
    cfg["listeners"][0]["port"] = ports["web"]
    cfg["services"][0]["endpoints"][0]["port"] = origin.server_port
    assert admin.call("/config")["revision"] == 0
    change = {"baseRevision": 0, "config": cfg, "reason": "本机 AI 路由验证"}
    print(admin.call("/preview", change)["changes"])
    route = admin.call("/simulate", {"config": cfg, "listenerId": "demo-web", "host": LOCAL,
                                    "path": "/ai/v1/chat/completions", "method": "POST"})
    assert route["routeId"] == "demo-ai" and route["action"] == "ai"
    result = admin.call("/publish", change)
    assert result["revision"] == 1 and result["ready"]

    def call(path, payload=None):
        headers = {"Content-Type": "application/json", "Authorization": "Bearer " + key}
        body = json.dumps(payload).encode() if payload else None
        with contextlib.closing(http.client.HTTPConnection(LOCAL, ports["web"], timeout=10)) as conn:
            conn.request("POST" if payload else "GET", "/ai/v1/" + path, body, headers)
            res = conn.getresponse()
            assert res.status == 200, res.status
            return json.loads(res.read())

    assert [item["id"] for item in call("models")["data"]] == ["chat"]
    reply = call("chat/completions", {"model": "chat", "messages": [{"role": "user", "content": "ping"}]})
    assert reply["model"] == "chat" and reply["choices"][0]["message"]["content"] == "ok"
    row = admin.call("/metrics")["ai"]["targets"][0]
    assert (row["id"], row["usageSamples"], row["inputTokens"], row["outputTokens"]) == ("demo-chat", 1, 3, 1)
    print(row)
PYTHON
```

应先看到资源变更清单，再看到部署 `demo-chat` 的统计，其中一次用量样本含 3 个输入和 1 个输出 Token。该结果验证别名转换和用量读取，只代表本机模拟响应。

### 2、验证更多协议

在仓库根目录运行独立的回环集成测试。显式设置待测二进制路径，避免跳过网关测试。

```bash
GATEPINE_TEST_BINARY="$PWD/target/release/gatepine" \
  python3 -B -m unittest discover -s tests -p test_ai_gateway.py
```

## 六、限制流量与处理切换

例如，在同一路由的 `chat` 别名下设置两个主部署和一个备部署。以下只展示调度参数，其余必填字段仍遵循第二节。

| 部署 | `priority` | `weight` | 何时使用 |
|---|---:|---:|---|
| A | 0 | 3 | 与 B 一起承担日常流量 |
| B | 0 | 1 | 与 A 一起承担日常流量 |
| C | 10 | 1 | A、B 均不可选，或两者均返回允许切换的错误 |

在三个目标均可用的情况下，第一次选择约有 75% 概率落到 A，25% 落到 B。小批量请求的实际比例可能偏离这一分布。

- 网关按路由、模型别名、客户端来源和任务类型筛选部署。在剩余候选中，从最小优先级开始按权重随机选择，同一请求不会重复选择相同部署。没有有效凭据、已达并发或速率上限、处于冷却中的部署会被跳过。
- 已发出推理请求后，只有上游明确返回 429 或 503 且尚未向客户端发送内容时，才尝试其他部署。一次客户端请求最多发起 3 次上游调用。超时、连接异常、解析失败和已开始的流都不会触发重新发送。客户端处理不确定结果时应先核对上游是否已执行请求。
- 全实例的 AI 推理请求默认最多同时在途 32 个。进程环境变量 `GATEPINE_AI_MAX_INFLIGHT` 可将总上限设为 1 至 1024 的整数，修改后重启生效。请勿将该变量作为密钥名，留空或数值超限会导致启动失败。网关在读取正文前检查总上限，流式响应持续占用名额直至结束或取消。单个部署同时受实例上限和 `maxConcurrency` 限制，调高前需估算并发缓冲占用。模型列表在本地处理，不占用该名额。
- 每个部署的每分钟请求数（RPM）使用独立的 60 秒固定窗口。一次准入占用一个配额，失败也会消耗配额。窗口以首个准入请求开始，关闭限额时仍累计次数，因此在窗口中途打开限额可能立即触发限制。
- 推理正文最大 2 MiB，读取时限 15 秒。路由绑定的策略可进一步限制体积。网关还限制 JSON 结构复杂度，避免大量细碎元素占用过多内存。等待上游响应头的时限由服务的 `timeoutMs` 控制。非流式响应须为未压缩的 `application/json`，读取正文上限 8 MiB、时限 120 秒。流式响应使用未压缩的 `text/event-stream`，单个上游事件最多 256 KiB，每次等待下一条可输出事件或结束标记的时限为 120 秒。

## 七、核对指标与定位故障

发布后在“AI 网关”查看各部署状态，或通过 `GET /admin/v1/metrics` 获取统计。先核对 `ai.targets` 中的部署 ID，再检查服务级的 `llm.services` 和整体请求量。调用方请求数与部署尝试次数可以不同。例如 A 返回 429 后由 B 成功处理，同一次业务请求先后占用了两个部署的配额。

| `ai.targets[]` 字段 | 如何解读 |
|---|---|
| `requests`、`active`、`errors` | 通过部署配额检查的累计次数、当前在途数、非 2xx 结束次数。已准入的请求即使转换失败也可能计入，不能直接用作供应商结算依据 |
| `limited` | 该部署因并发上限、RPM 或冷却被跳过的次数。请求仍有可能由另一部署成功完成 |
| `cooldownSeconds` | 部署以 429 或 503 结束时进入 10 秒冷却。剩余秒数向上取整，0 表示没有冷却限制 |
| `inputTokens`、`outputTokens`、`usageSamples` | 成功响应中可读的输入和输出 Token 总量及有效样本数。用量缺失、流式传输中断等情况都可能导致缺样。没有样本不能推断实际用量为零 |

`ai` 在配置含有部署时出现。删除部署后不再显示对应行。部署 ID、协议、服务 ID、上游模型、基础路径和密钥引用均未改变时，发布保留统计、配额窗口和冷却状态。例如只改别名或权重不会清零。改变上述任一标识或重启进程后，重新累计该部署的数据。

`llm` 在产生可统计的响应后出现。AI 路由自动按最终服务记录，服务无须额外开启 `llm`。同一服务若还开启了普通代理的用量观察，服务级计数会包含两类请求。整体请求统计中也可能包含本地生成的列表和鉴权拒绝。因此排查限流时，先看策略级速率和全局并发，再按部署核对 `active`、`limited` 和 `cooldownSeconds`。

上游错误正文不会作为模型结果直接透传。处理错误时先检查 HTTP 状态码，再按响应类型解析。请求格式、分块解析与错误码见 [AI 业务 API](../10-developer-api/03-ai-api.md)。发布、预览和恢复步骤见[管理 API](../10-developer-api/01-management-api.md)。需要撤销变更时，先预览上一版完整配置，确认其引用的进程环境、服务和端口仍可用，再回滚。
