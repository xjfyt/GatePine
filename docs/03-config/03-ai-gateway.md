# 接入 AI 网关

> **对应代码**
> - `src/model.rs`、`src/ai/validation.rs` — 模型部署和跨资源校验
> - `src/web.rs`、`src/policy.rs`、`src/ai/request.rs` — 入口鉴权、请求限制和供应商凭据
> - `src/policy/consumer.rs`、`src/pool/limits.rs` — 调用方请求窗口和服务级并发
> - `src/ai.rs`、`src/ai/stats.rs`、`src/llm.rs` — 选择部署、限制配额和统计用量
> - `src/ai/adapters.rs`、`src/ai/responses.rs`、`web/src/components/ai/presets.ts` — 协议适配和控制台预设
> - `examples/ai-loopback.json`、`scripts/smoke.py` — 单路由、单部署回环示例和演示进程管理
>
> **维护提示** — 调整供应商适配、密钥约束、调度规则、资源上限或用量统计时同步核对
> **最后验证** — 2027-01-01，macOS ARM64 既有回环示例和协议测试通过。Responses 的结构化输出与单函数往返按代码和契约静态核对，未连接商业模型供应商

## 一、选择接入方式

接入新端点前先看[供应商兼容清单](./05-providers.md)，区分预设、隔离协议验证和真实模型权限。按部署声明[模型能力](./04-ai-capabilities.md)，用[长流验证](../05-maintenance/05-stream-bench.md)检查输出、用量与取消。

普通网站、API 和四层代理沿用[原有配置](./01-configuration.md)。如果应用直接使用供应商原生协议，只需要观察返回的用量，可在 `proxy` 路由的上游服务开启 `llm`。需要在多个供应商之间分流、对外固定模型名或集中注入上游凭据时，在 HTTP(S) 监听器上单独创建 `action: "ai"` 路由。

[回环示例](../../examples/ai-loopback.json)在 `/ai` 下提供接口。调用方使用的模型名始终是 `chat`。部署 `demo-chat` 将它映射为服务 `demo-origin` 上的 `demo-chat-v1`。换模型时保持别名和入口路径不变，应用即可沿用原配置。

| 客户端调用 | 行为 |
|---|---|
| `GET /ai/v1/models` | 列出当前路由对该来源和调用方都开放的模型别名。网关在本地生成列表，上游可用性需另行验证 |
| `POST /ai/v1/chat/completions` | 按 JSON 正文的 `model` 选择部署。普通请求返回 JSON，`stream: true` 使用 SSE |
| `POST /ai/v1/embeddings` | 仅使用允许向量任务的 `openai` 部署，返回 JSON。需确认后端模型支持向量化 |
| `POST /ai/v1/responses` | 仅使用明确设置 `task: "responses"` 的 `openai` 部署。支持无状态文本、按需启用的结构化回答与单函数调用，均可使用 JSON 和 SSE |

如果 `pathPrefix` 为 `/`，客户端直接使用 `/v1/...`。客户端库自动补全接口名时，示例的基础地址填 `http://127.0.0.1:18081/ai/v1`。不要追加查询参数。POST 使用未压缩的 `application/json`。

## 二、配置入口和部署

先准备服务、策略和路由，最后在“AI 网关”中绑定部署。使用供应商预设时也可在创建部署时一并创建服务。所有引用需在同一份草案中齐全后再预览。

1. 在“上游服务”中创建 `http` 或 `https` 服务，[回源 Host](./01-configuration.md) 选择“目标节点”，即关闭 `preserveHost`、省略 `hostHeader`，另将 `serverName` 留空。除回环测试外，使用 HTTPS、单一节点和供应商密钥。按实际客户端来源设置服务的 IP 名单。
2. 在“访问策略”中选择单密钥 `apiKeyEnv` 或配置业务调用方 `consumers`，可同时设置每秒速率、正文大小和来源限制。多个路由共用同一策略 ID 时，共享该策略的速率窗口。
3. 在“路由规则”中选择 HTTP(S) 监听器、域名和路径前缀，选择“AI 网关”动作并绑定上述策略。需要同时提供模型列表和推理接口时，允许 GET 和 POST。路由的 `serviceId`、`query`、`mount`、`redirect`、`rewritePrefix` 留空，关闭精确路径、普通代理灰度、`stripPrefix` 和 `spa`。模型分流在部署上配置。
4. 为该路由建立至少一个部署。在同一路由上复用同一别名可配置多组目标。移除最后一个部署时同时移除该 AI 路由，或先绑定替代部署。

配置的根字段 `aiTargets` 最多容纳 512 个部署。没有部署时可省略该字段。**发布会替换完整配置**，已有实例须先读取现行配置并保留其他资源，尤其注意保留传统站点和端口转发。

| `aiTargets[]` 字段 | 取值与含义 |
|---|---|
| `id`、`routeId`、`serviceId` | 分别对应唯一部署标识、AI 路由和上游服务。部署标识沿用普通资源 ID 规则 |
| `alias`、`model` | 对外别名和上游真实模型名，各 1 至 128 个 ASCII 字母、数字或 `._:/-`。禁用 `..`、空路径段和单独的点段。Gemini 上游模型名不含 `/` 或 `:` |
| `provider` | 填写所用的协议适配器 `openai`、`anthropic` 或 `gemini` |
| `task` | 选择 `chat`、`embeddings` 或 `responses`。省略或空串保留原有任务范围，详见下表 |
| `capabilities` | 按部署设置[可选能力](./04-ai-capabilities.md)。省略或填 `null` 时沿用该任务默认值。空数组关闭所有可选能力 |
| `basePath` | 省略或空串使用协议默认前缀。自定义时填写规范绝对路径，最长 1024 字节。除 `/` 外不能以斜杠结尾。填 `/` 表示不加前缀 |
| `keyEnv` | 供应商密钥的环境变量名。只有全部节点都直接填写回环 IP 时才可省略，主机名 `localhost` 不符合此条件 |
| `priority` | 0 至 1000，默认 0，数值较小的部署先选。此处与 HTTP 路由匹配优先级的方向不同 |
| `weight` | 同优先级的相对权重，范围 0 至 1000。省略或 0 作为 1，不能用权重 0 停用部署 |
| `maxConcurrency` | 单部署最大在途请求数，范围 0 至 1024。省略或 0 使用 32 |
| `rpm` | 每分钟请求数上限，范围 0 至 1,000,000。省略或 0 关闭该项限制 |
| `tpm` | 每分钟已上报的输入和输出 Token 合计软上限，范围 0 至 1,000,000,000。省略或 0 关闭该项限制 |

### 1、给别名分配任务

任务由客户端调用的路径决定。网关先筛选允许该任务且满足请求能力组合的部署，再在其中按优先级和权重调度。

| 部署的 `task` | `openai` | `anthropic`、`gemini` |
|---|---|---|
| 空串或省略 | 对话、向量 | 对话 |
| `chat` | 仅对话 | 仅对话 |
| `embeddings` | 仅向量 | 发布校验拒绝 |
| `responses` | 仅无状态 Responses | 发布校验拒绝 |

例如，同一路由下有两个部署，都叫 `assistant`。对话部署设为 `chat`，向量部署设为 `embeddings`，请求分别命中各自的模型。若对话部署保留空任务且使用 `openai`，它也会参与向量分流。已有配置升级时应先检查这些空值。模型列表对同名别名去重，无法从列表判断任务是否可用。

## 三、分开管理调用方与供应商凭据

配置、版本记录和示例只填写环境变量名。在启动网关的进程环境中注入值。变更进程环境后需要重新启动实例。对外提供推理服务时使用 HTTPS 入口，保护调用方的凭据与请求内容。

| 用途 | 配置与传递方式 |
|---|---|
| 客户端调用网关 | 策略的 `apiKeyEnv` 或调用方的 `keyEnvs`，例如 `GATEPINE_KEY_DEMO`。客户端在 `Authorization: Bearer …` 和 `X-API-Key` 中任选一种，每个请求只发送一次 |
| 网关调用供应商 | 部署的 `keyEnv` 例如 `GATEPINE_AI_CHAT`。另设同名加 `_ORIGIN` 的环境变量，值必须精确匹配网关配置的协议、节点与端口 |
| 管理配置与统计 | 使用独立的管理会话或[管理访问密钥](../10-developer-api/02-access-keys.md)。预览与读取配置需要 `config:read`，发布与回滚需要 `config:write`，读取统计需要 `metrics:read` |

例如，节点是 `models.example.org` 的 443 端口，协议为 `https`。配置 `keyEnv` 为 `GATEPINE_AI_CHAT`，由运行环境注入该名称对应的密钥，并设置 `GATEPINE_AI_CHAT_ORIGIN=https://models.example.org:443`。端口即使是默认值也要保留，结尾不加斜杠或路径。IPv6 地址使用方括号。每个带凭据的服务只能有一个节点。多个主机分别建服务和部署，分别绑定凭据与地址。

`keyEnv` 以 `GATEPINE_AI_` 开头，后缀仅允许大写字母、数字与下划线，名称总长不超过 128 字节。密钥值须为 1 至 8192 个非空白 ASCII 可见字符。预览校验配置关系，实际转发时才检查进程中的凭据。调用方的认证头和自定义头不会直接传给供应商。不要在策略、备注、发布原因中写入密钥正文。

### 1、限制调用方可用的模型

在同一入口向多个应用提供不同模型时，按[业务调用方配置](./01-configuration.md)填写 `consumers`，不要同时保留单密钥字段。每个调用方的 `models` 填公开别名，例如 `["chat"]`。空数组允许该调用方使用路由和来源规则放行的所有别名。若同一别名提供多种任务，授权覆盖这个别名下的所有任务。希望分别授权时，使用不同的别名或不同的入口策略。

模型列表与实际调用都按别名授权。调用方请求未获授权的模型时返回 403，错误码为 `model_forbidden`。服务 IP 名单仍会生效。若启用可信代理，使用业务监听器解析出的客户端地址。设置路由 `requestId: true` 后，供应商收到网关生成的 `X-Request-ID`，同一次请求切换部署时沿用该值。

调用方的 `rpm` 对共享该策略的所有入口生效。查询模型列表、已通过入口准入但随后被拒绝的模型调用都计一次。切换部署时不重复占用调用方额度。管理员可通过 `GET /admin/v1/metrics` 的 `consumers` 按 `policy` 和 `consumer` 查找当前窗口的 `windowRequests`、累计准入数 `requests` 与累计额度拒绝数 `rejected`。调用方限流发生在模型协议处理之前，遇到 429 应先检查状态码及 `Retry-After`，不能假定总有 JSON 错误体。

## 四、按协议选择上游

客户端统一使用前述接口。供应商的 API 基础路径放在部署上，主机名和端口放在服务上。选择协议时需要同时核对模型支持的任务、请求参数和响应格式。

| `provider` | 聊天请求默认路径 | 供应商认证头 |
|---|---|---|
| `openai` | `/v1/chat/completions` | `Authorization: Bearer …` |
| `anthropic` | `/v1/messages` | `x-api-key`，附加 `anthropic-version: 2023-06-01` |
| `gemini` | `/v1beta/models/{model}:generateContent`，流式使用 `streamGenerateContent?alt=sse` | `x-goog-api-key` |

例如，兼容服务的完整聊天路径为 `/compatible/v1/chat/completions` 时，选 `openai` 并将 `basePath` 设为 `/compatible/v1`。不要再填写 `/chat/completions`。向量和 Responses 请求在各自的部署前缀后拼接 `/embeddings` 和 `/responses`。需要其他私有协议或自定义认证头时，先核对现有适配器是否适用。

控制台提供 16 个预设。初次选择预设时，未指定任务的部署默认设为“仅对话”。需要向量或 Responses 时，请确认供应商和模型都支持对应接口，再修改任务。表中的地区和路径是表单初值，使用前应核对账号所属区域、模型权限、推理接入点和凭据绑定。

| 预设 | 需要核对的部署参数 |
|---|---|
| DeepSeek、[阿里云百炼](https://help.aliyun.com/zh/model-studio/compatibility-of-openai-with-dashscope)、火山方舟、智谱 GLM、Kimi | DeepSeek 使用根路径。百炼北京预设需要工作空间 ID，方舟模型名按实际接入点填写 |
| [硅基流动](https://docs.siliconflow.cn/docs/api/chat-completions-post)、[百度千帆](https://cloud.baidu.com/doc/qianfan-api/s/wmwbl48n4)、[MiniMax](https://platform.minimax.io/docs/api-reference/text-openai-api) | 硅基流动选中国区，千帆使用 `/v2`，MiniMax 使用国际站 |
| OpenAI、Anthropic、Google Gemini | 分别使用原生协议适配器，认证头和默认路径见上表 |
| Mistral、Groq、[OpenRouter](https://openrouter.ai/docs/api/api-reference/chat/create-a-chat-completion)、[Together AI](https://docs.together.ai/docs/administration/api-keys)、[Fireworks AI](https://docs.fireworks.ai/getting-started/quickstart) | 均使用 `openai` 兼容协议。五个预设的基础路径依次为 `/v1`、`/openai/v1`、`/api/v1`、`/v1`、`/inference/v1`。按供应商要求填写包含组织前缀的模型名 |

同一别名的多个部署应支持相同的输入格式。切换供应商前先单独验证模型参数。若供应商不接受同样的参数，请分配不同别名。

- `openai` 的对话和向量请求保留推理参数，将请求的 `model` 替换为部署模型名。不能在 JSON 正文中指定 `api_key`、`base_url`、`headers` 等连接设置。响应按兼容协议筛选字段。需要统计流式对话用量且上游支持时，请在请求正文中附加 `"stream_options": {"include_usage": true}`，网关不会强制添加该参数。
- `anthropic` 将开头的 `system` 和 `developer` 消息转为系统指令，支持用户文本、HTTPS 图片地址、部分 Base64 内嵌图片和函数工具。只支持单个候选结果。输出上限使用 `max_tokens` 或 `max_completion_tokens`，两者不能同时指定，都省略时取 4096。
- `gemini` 支持单个候选结果、前置系统指令、用户消息中的内嵌图片和 WAV 或 MP3 音频、函数工具，以及非严格模式的 JSON Schema。图片只接受内嵌数据，不支持远程地址。多轮工具调用需原样保留工具项里的 `extra_content.google.thought_signature`。返回文本或工具调用，输出 Token 包括供应商报告的思考用量。

以上工具支持指转换函数定义、调用和结果，实际执行由业务应用负责。

### 1、无状态 Responses

在 `/ai` 下建立一个 `task: "responses"` 的部署，别名填 `assistant`，上游模型名填服务实际提供的名称。向 `POST /ai/v1/responses` 发送下方正文，并使用第三节的业务调用凭据。原始回环示例没有该部署。

```json
{
  "model": "assistant",
  "input": "请用一句话解释反向代理。",
  "max_output_tokens": 128,
  "stream": false
}
```

- `input` 可以是非空字符串，也可以是包含完整上下文的非空消息数组。每条消息使用 `system`、`developer`、`user` 或 `assistant` 角色，`content` 使用非空文本或由 `input_text` 组成的非空数组。可选参数包括 `instructions`、`temperature`、`top_p`、`max_output_tokens` 和 `stream`。
- 请求只接受明确支持的字段。托管工具、文件、图片、`conversation` 和 `previous_response_id` 等参数会导致请求被拒绝。若提供 `store` 或 `background`，只能填 `false`。网关发往上游时强制设置 `store: false`，上游的数据保留政策仍需单独确认。
- 响应中的模型名是别名，响应和消息标识由网关生成，不能用于读取历史记录或续接会话。请检查 `status` 是否为 `completed`，并区分输出文本与拒答。遇到 `incomplete` 时检查 `incomplete_details`。
- 开启 `stream: true` 后按 SSE 事件类型读取。以 `response.completed` 或 `response.incomplete` 确认结束，无需等待对话接口的 `[DONE]`。未收到结束事件即断开时，应按中断处理，避免重复计费。

需要模型按 JSON 格式回答时，在已验证支持的部署上显式启用 `jsonObject` 或 `jsonSchema`。例如要保留普通文本流，同时支持流式 JSON Schema，设置 `capabilities: ["stream","jsonSchema"]`。只给另一个部署启用 `stream` 无法满足组合请求。调用方通过 [`text.format` 指定格式](../10-developer-api/03-ai-api.md)，业务程序在收到完整回答后校验结果。

需要应用侧函数调用时，先用单一别名验证模型能在不携带供应商历史句柄和推理项的情况下接收结果。为该部署显式声明 `tools`。例如 `["stream","tools","jsonSchema"]` 允许同一请求携带函数、指定 JSON Schema 并使用流式返回。模型每次最多提出一个函数调用，应用检查终态、权限和参数后决定是否执行。第二次请求须重新带上函数定义、所需文本和成对的调用与结果。两次分别准入和计量。参见[函数请求和回传示例](../10-developer-api/03-ai-api.md)及[供应商验收清单](./05-providers.md)。

回退前停止新请求使用旧程序不认识的能力，移除相应声明并重新发布。仅支持文本的早期版本只接受 `stream`，已支持结构化回答的版本可能仍需移除 `tools`。需要恢复默认文本和文本流时省略 `capabilities`。等旧流和报告排空后再更换程序，并保留旧版能读取的配置备份。

## 五、在独立进程验证示例

### 1、预览、试算、发布和请求

以下命令从仓库根目录运行，需要 Python 3 和已构建的 `target/release/gatepine`。脚本使用临时目录和回环端口，将示例中的两个端口替换为空闲端口，并在进程内生成临时账号与客户端凭据。脚本只修改内存中的配置，为调用方开放 `chat`，另设一个未授权的 `internal` 别名。两个部署都使用同一回环服务。模拟服务只接受上游模型名 `demo-chat-v1`，并返回固定的测试用量。脚本结束时停止进程并释放临时目录，无需连接外部模型。

```bash
python3 -B - <<'PYTHON'
import contextlib, http.client, http.server, json, pathlib, secrets, tempfile, uuid
from scripts.smoke import LOCAL, fixture_ports, gateway, random_password, running_server

class Origin(http.server.BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        req = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
        assert self.path == "/v1/chat/completions"
        assert req["model"] == "demo-chat-v1"
        assert not self.headers.get("Authorization") and not self.headers.get("X-API-Key")
        self.server.request_id = self.headers["X-Request-ID"]
        assert uuid.UUID(self.server.request_id).version == 4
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
    cfg["routes"][0]["requestId"] = True
    policy = cfg["policies"][0]
    policy["consumers"] = [{"id": "portal", "keyEnvs": [policy.pop("apiKeyEnv")],
                            "models": ["chat"], "rpm": 4}]
    cfg["aiTargets"][0].update(task="chat", tpm=4)
    cfg["aiTargets"].append(dict(cfg["aiTargets"][0], id="internal-only", alias="internal"))
    assert admin.call("/config")["revision"] == 0
    change = {"baseRevision": 0, "config": cfg, "reason": "本机 AI 路由验证"}
    print(admin.call("/preview", change)["changes"])
    route = admin.call("/simulate", {"config": cfg, "listenerId": "demo-web", "host": LOCAL,
                                    "path": "/ai/v1/chat/completions", "method": "POST"})
    assert route["routeId"] == "demo-ai" and route["action"] == "ai"
    result = admin.call("/publish", change)
    assert result["revision"] == 1 and result["ready"]

    def call(path, payload=None, expected=200):
        headers = {"Content-Type": "application/json", "Authorization": "Bearer " + key}
        body = json.dumps(payload).encode() if payload else None
        with contextlib.closing(http.client.HTTPConnection(LOCAL, ports["web"], timeout=10)) as conn:
            conn.request("POST" if payload else "GET", "/ai/v1/" + path, body, headers)
            res = conn.getresponse()
            assert res.status == expected, res.status
            if path == "chat/completions" and expected == 200:
                assert res.getheader("X-Request-ID") == origin.request_id
            if path == "models" and expected == 429:
                assert int(res.getheader("Retry-After")) > 0
                res.read()
                return None
            return json.loads(res.read())

    assert [item["id"] for item in call("models")["data"]] == ["chat"]
    message = {"model": "chat", "messages": [{"role": "user", "content": "ping"}]}
    blocked = call("chat/completions", dict(message, model="internal"), expected=403)
    assert blocked["error"]["code"] == "model_forbidden"
    reply = call("chat/completions", message)
    assert reply["model"] == "chat" and reply["choices"][0]["message"]["content"] == "ok"
    denied = call("chat/completions", message, expected=429)
    assert denied["error"]["code"] == "target_unavailable"
    assert call("models", expected=429) is None
    metrics = admin.call("/metrics")
    caller, = metrics["consumers"]
    assert (caller["consumer"], caller["windowRequests"], caller["rejected"]) == ("portal", 4, 1)
    assert any(log.get("requestId") == origin.request_id for log in metrics["logs"])
    row = next(t for t in metrics["ai"]["targets"] if t["id"] == "demo-chat")
    assert (row["id"], row["usageSamples"], row["inputTokens"], row["outputTokens"]) == ("demo-chat", 1, 3, 1)
    assert (row["windowRequests"], row["windowTokens"], row["quotaLimited"]) == (1, 4, 1)
    print(caller, row)
PYTHON
```

应先看到资源变更清单，再看到 `portal` 与 `demo-chat` 的统计。模型列表只含 `chat`，请求 `internal` 返回 403。首条已授权的对话消耗 3 个输入和 1 个输出 Token。下一条对话触发部署的 Token 上限，返回 429，部署的 `windowRequests` 保持 1。至此调用方已获准 4 次请求，再次列出模型触发调用方额度，返回带 `Retry-After` 的 429。该结果只代表本机模拟响应。

### 2、验证更多协议

在仓库根目录运行独立的回环集成测试。显式设置待测二进制路径，避免跳过网关测试。

```bash
GATEPINE_TEST_BINARY="$PWD/target/release/gatepine" \
  python3 -B -m unittest discover -s tests -p 'test_ai_*.py'
GATEPINE_TEST_BINARY="$PWD/target/release/gatepine" \
  python3 -B -m unittest discover -s tests -p 'test_consumers.py'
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
- 网关收到可切换的 429 或 503 响应头后立即让该部署冷却。上游只提供一个十进制整数形式的 `Retry-After` 时，按秒计算，最短 1 秒，最长 300 秒。缺失、重复、HTTP 日期或其他格式使用默认 10 秒。并发请求只延长现有冷却，不缩短。冷却期间其他部署仍可提供服务。
- 同一服务上的不同部署与普通代理共享服务的 `maxInFlight`。服务并发已满时网关返回 503 和 `service_busy`。已通过入口的请求计入调用方额度。服务满载或没有健康节点时，未发出的尝试不会消耗部署配额，也不触发供应商冷却或切换。
- 服务的 `responseIdleMs` 另行限制等待上游正文的时间，设置时考虑模型生成首段和事件间隔。非流式响应在转换过程中超时可能返回 502。流式响应已经开始时，网关中断传输，客户端需检查正常结束事件。排查时核对 `serviceLimits[].idleTimeouts` 和访问日志的 `idle_timeout`。
- 推理正文最大 2 MiB，读取时限 15 秒。路由绑定的策略可进一步限制体积。网关还限制 JSON 结构复杂度，避免大量细碎元素占用过多内存。等待上游响应头的时限由服务的 `timeoutMs` 控制。非流式响应须为未压缩的 `application/json`，读取正文上限 8 MiB、时限 120 秒。流式响应使用未压缩的 `text/event-stream`，单个上游事件最多 256 KiB，每次等待下一条可输出事件或结束标记的时限为 120 秒。

### 1、每分钟请求数与 Token 用量

每个部署在本实例内独立计量。首个准入请求开启 60 秒固定窗口，到期后由下一次准入开新窗口。每分钟请求数（RPM）与每分钟 Token 数（TPM）共享这个窗口。关闭限制仍会累计用量，因此中途打开或调低限额可能立即触发限制。

| 限额 | 计入时机 | 达到上限后 |
|---|---|---|
| RPM | 请求转换成功并通过部署准入后计一次，后续失败也计入。未通过转换或准入的不占用次数 | 跳过该部署，继续检查同一任务的其他候选 |
| TPM | 准入窗口内结束、响应成功且取到有效用量时，累计输入与输出 Token。跨窗结束的长请求只更新累计用量 | 跳过该部署，已经开始的请求仍可继续，窗口最终用量可能超限 |

例如，`tpm` 设为 1,000，窗口内已有 920 个 Token，两个并发请求同时获准。第一个完成并上报 130 个后，当前用量升至 1,050，新的调用会避开这个部署。另一个请求若仍在本窗口内正常完成，其用量继续计入。所有符合条件的部署均因限额、并发或冷却不可用时，网关返回 429。

TPM 依赖可读取的实际用量，不预估在途输出。AI 适配器直接读取 JSON 的数字用量。处理对话和 Responses 的 SSE 时保留最后一份完整用量，正常结束后计入一次，不累加重复事件。供应商未返回用量、流被取消或发生错误时，统计会缺失。需要控制成本时，应同时约束并发、RPM 和供应商侧预算，避免仅依赖 TPM。

普通 `proxy` 路由上的 `llm` 被动观察器最多同时处理 128 个响应，单个文档或 SSE 事件的观察上限为 64 KiB，整条流为 8 MiB。AI 适配器直接获取的用量不受这些观察上限影响，仍需遵守上文的协议限制，例如单个上游 SSE 事件最多 256 KiB。

## 七、核对指标与定位故障

发布后在“AI 网关”查看各部署状态，或通过 `GET /admin/v1/metrics` 获取统计。先核对 `ai.targets` 中的部署 ID，再检查服务级的 `llm.services` 和整体请求量。调用方请求数与部署尝试次数可以不同。例如 A 返回 429 后由 B 成功处理，同一次业务请求先后占用了两个部署的配额。

| `ai.targets[]` 字段 | 如何解读 |
|---|---|
| `requests`、`active`、`errors` | 通过部署准入的累计次数、当前在途数、非 2xx 结束次数，不能直接用作供应商结算依据 |
| `limited`、`quotaLimited` | 前者统计并发、RPM、TPM 或冷却导致的累计跳过次数。后者只统计其中触发 RPM 或 TPM 的次数，不应相加。请求可能由另一部署成功处理 |
| `windowRequests`、`windowTokens` | 当前窗口内的准入次数与已计入 Token 数。窗口到期后均显示 0 |
| `windowRemainingSeconds` | 当前配额窗口的剩余秒数，向上取整。0 表示尚未开始或已到期 |
| `cooldownSeconds` | 单独计算的冷却剩余秒数，向上取整。冷却可延续到下一个配额窗口 |
| `inputTokens`、`outputTokens`、`usageSamples` | 成功响应中可读的输入和输出 Token 总量及有效样本数。用量缺失、流式传输中断等情况都可能导致缺样。没有样本不能推断实际用量为零 |

`ai` 在配置含有部署时出现。删除部署后不再显示对应行。部署 ID、协议、服务 ID、上游模型、基础路径和密钥引用均未改变时，发布保留统计、配额窗口和冷却状态。例如只改别名、任务、权重或限额不会清零。改变上述任一标识或重启进程后，重新累计该部署的数据。

`llm` 在产生可统计的响应后出现。AI 路由自动按最终服务记录，服务无须额外开启 `llm`。同一服务若还开启了普通代理的用量观察，服务级计数会包含两类请求。整体请求统计中也可能包含本地生成的列表和鉴权拒绝。因此排查限流时，先看策略级速率和全局并发，再按部署核对 `active`、`limited` 和 `cooldownSeconds`。

上游错误正文不会作为模型结果直接透传。处理错误时先检查 HTTP 状态码，再按响应类型解析。请求格式、分块解析与错误码见 [AI 业务 API](../10-developer-api/03-ai-api.md)。发布、预览和恢复步骤见[管理 API](../10-developer-api/01-management-api.md)。需要撤销变更时，先预览上一版完整配置，确认其引用的进程环境、服务和端口仍可用，再回滚。
