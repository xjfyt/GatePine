# AI 业务 API

> **对应代码**
> - `src/web.rs`、`src/policy.rs` — 业务路由和客户端鉴权
> - `src/policy/consumer.rs`、`src/acl/trusted.rs`、`src/pool/limits.rs` — 调用方额度、可信代理来源和服务并发
> - `src/ai.rs`、`src/ai/request.rs` — 模型列表、部署选择、输入校验与错误码
> - `src/ai/capabilities.rs`、`src/ai/stats/decisions.rs` — 可选能力匹配和有限的调度记录
> - `src/plugins.rs` — 内置业务鉴权后的可选准入检查
> - `src/ai/adapters.rs`、`src/ai/adapters/openai.rs` — 协议转换、响应格式和用量
> - `src/ai/adapters/sse.rs` — 事件边界、结束标记和中断
> - `src/ai/responses.rs`、`src/ai/responses/events.rs` — 无状态请求、输出格式、响应字段和具名事件
> - `src/ai/responses/tools.rs`、`src/ai/responses/history.rs`、`src/ai/responses/project.rs`、`src/ai/responses/events/call.rs` — 函数定义、调用配对、本地标识和参数分片
> - `src/ai/stats.rs` — 并发、请求额度与冷却
> - `tests/test_responses_format.py`、`tests/test_responses_tools.py` — Responses 的格式校验、函数回合、流式输出与候选切换
> - `tests/test_ai_gateway.py`、`tests/test_ai_governance.py`、`tests/test_ai_capabilities.py`、`tests/test_consumers.py`、`tests/test_upstream_limits.py` — 回环供应商、部署调度、调用方授权和服务容量验证
>
> **维护提示** — 修改客户端凭据、端点、流式协议、参数支持和错误码时同步更新业务 OpenAPI
> **最后验证** — 2027-01-01，macOS arm64 通过 OpenAPI 与示例校验。回环核对四个端点、能力不匹配错误、Chat 与 Responses 的 SSE 事件。Responses 的格式与函数按代码和契约静态核对。其余验证见[工程进度](../../PROGRESS.md)，商业供应商支持情况需按端点和模型另行验证

## 一、确定业务地址与凭据

从已发布的 HTTP(S) 监听、域名和 AI 路由前缀拼出业务地址。使用[业务 OpenAPI 3.1](./ai-openapi.yaml) 生成客户端时，把示例 `servers` 换成自己的业务地址。模型调用与[管理 API](./01-management-api.md) 分开配置，业务客户端只持有访问策略指定的调用密钥。

| 客户端设置 | [回环示例](../../examples/ai-loopback.json)中的值 |
|---|---|
| 业务地址 | `http://127.0.0.1:18081/ai` |
| 自动追加 `/chat/completions` 的 SDK 基础地址 | `http://127.0.0.1:18081/ai/v1` |
| 模型名 | `chat`。填部署公开的 `alias`，上游真实模型名由网关替换 |
| 鉴权 | `Authorization: Bearer <业务密钥>` 或 `X-API-Key: <业务密钥>`。只能发送一个凭据头，禁止重复 |

路由前缀为 `/` 时直接从 `/v1` 开始拼接。跨主机时使用受信任的 HTTPS 地址。全部接口均拒绝查询参数。业务请求头中不要携带管理凭据或供应商凭据。部署方式及环境变量见[接入 AI 网关](../03-config/03-ai-gateway.md)。

路由可用 `apiKeyEnv` 指定一把业务密钥，或通过 `consumers` 绑定调用方。两种方式使用相同的业务认证头。启用调用方后，名下多个凭据共享同一策略内的请求额度、并发上限、Token 软限额与公开模型别名范围。模型列表查询和推理请求每次准入各计一次，后续业务错误仍计入，网关内部的部署切换不重复计数。客户端自行重发会成为新请求。配置与统计规则见[管理 API](./01-management-api.md)。

调用方策略可以将并发名额保留到响应结束或取消。Token 软限额只统计同一固定窗口中已准入且成功上报的完整用量，达到上限后暂停新的 AI 请求。未结束的长流仍可继续，不预扣或估算。如启用[本机插件](../04-modules/04-extensions.md)，插件在内置鉴权之后授权。客户端仍只提交业务凭据，AI 路由禁止向插件转交 Bearer。

业务监听启用可信代理时，前置代理负责重建或追加 `X-Forwarded-For`，一般客户端无需填写。路由开启 `requestId` 时，记录响应中的 `X-Request-ID` 以便运维人员关联近期日志。该值由网关生成，回源时也会发送给供应商，与模型响应 JSON 的 `id` 用途不同。

## 二、选择请求与响应格式

以下路径均相对于业务地址。POST 请求发送未压缩的 `application/json` 正文，最多 2 MiB，读取时限 15 秒。策略可施加更低的正文上限。对包含大量小元素的 JSON 另有结构复杂度限制。

进程内 AI POST 默认最多同时处理 32 个，启动时可用 `GATEPINE_AI_MAX_INFLIGHT` 设为 1 至 1024。单部署 `maxConcurrency` 另行生效。进程名额从读取请求体前一直保留到响应完成或取消，长时间未读完的流也会占用名额。回源服务还可设置 `maxInFlight` 和 `responseIdleMs`，分别限制在途回源数量和等待上游正文的空闲时间。普通代理与 AI 部署指向同一服务时共用服务名额。服务空闲限制可能早于下文的协议读取时限触发。

同一路由和模型别名可以绑定多个任务。网关先按任务、别名、授权、来源和[部署能力](../03-config/04-ai-capabilities.md)筛选，再按优先级和权重选取。任务与能力由请求路径和正文推导，不要在正文添加管理字段 `task` 或 `capabilities`。

| 接口 | 部署的 `task` | 上游协议 |
|---|---|---|
| `POST /v1/chat/completions` | 空或 `chat` | `openai`、`anthropic`、`gemini` |
| `POST /v1/embeddings` | 空或 `embeddings` | `openai` |
| `POST /v1/responses` | `responses` | `openai` |

### 1、查询可见模型

`GET /v1/models` 按路由、调用方授权与服务来源规则过滤、去重并排序。调用方 `models` 为空时不额外筛选，非空时只展示及允许调用其中的公开别名。返回的 `data[].id` 可用作相应任务的 `model`。此调用不连接供应商，也不列出各别名可用的任务、能力、冷却状态或剩余额度。返回某个别名不代表它可以接收任意参数组合。

```json
{"object":"list","data":[{"id":"chat","object":"model","created":0,"owned_by":"gatepine"}]}
```

### 2、提交对话

`POST /v1/chat/completions` 要求非空 `model` 和非空 `messages` 数组。跨协议路由宜先用文本消息验证，同一别名下的部署应支持调用方所需的参数。不要在 JSON 中加入上游地址、密钥或传输头。附加参数是否支持取决于上游协议和具体模型。

```json
{"model":"chat","messages":[{"role":"user","content":"请用一句话介绍反向代理"}],"stream":false}
```

省略 `stream` 或设为 `false` 时，成功响应是 JSON，常规文本位于 `choices[].message.content`。返回的 `model` 仍为请求别名。上游有报告时可读取 `usage.prompt_tokens` 和 `usage.completion_tokens`。缺少用量时应记录为未知。

非流式上游 JSON 正文最大 8 MiB，收到响应头后最多读取 120 秒。结构过于复杂的 JSON 也可能被拒绝。

在显式声明能力的部署上，工具定义、选择或结果需要 `tools`，图像内容块需要 `vision`，`response_format.type` 为 `json_object` 或 `json_schema` 时分别需要 `jsonObject` 或 `jsonSchema`。流式调用还要有 `stream`。若请求 `stream_options.include_usage=true`，还需 `streamUsage`，上游仍可能不返回用量。单个部署须满足本次全部要求。未声明能力时由适配器和上游决定是否接受这些参数。

使用函数工具时，`tools[].function.parameters` 传 JSON Schema。模型生成的函数调用可从 `message.tool_calls` 读取，`function.arguments` 是 JSON 字符串。由应用校验并执行工具，随后用 `role=tool` 和匹配的 `tool_call_id` 回传结果。使用结构化输出时，`response_format` 的取值须与协议和实际模型匹配。将 Anthropic 与 Gemini 部署放在同一别名下时，建议使用单个候选结果，并省略两者语义不同的 `json_schema.strict`。

### 3、读取对话的流式响应

将 `stream` 设为布尔值 `true`，使用支持 SSE 的 HTTP 客户端逐事件读取 `text/event-stream`。必须先检查响应状态，传输过程中一次读取可能包含多个事件，也可能只有半个 UTF-8 字符。

1. 按 SSE 事件边界组装 `data`，不要逐网络分片调用 JSON 解析器。遇到 `[DONE]` 后正常结束。
2. 其余 `data` 按 JSON 解析。遍历 `choices`，按 `index` 拼接各自的 `delta.content`。工具参数再按 `delta.tool_calls[].index` 分组拼接，收齐后解析。只有角色或结束原因的块可能没有文本。用量块的 `choices` 可以为空。
3. 看到 `finish_reason` 后仍应读到结束标记，以接收末尾用量。连接提前断开时将会话标为未完成。网关不会在已发送的响应后切换到另一部署重放。

上游单个 SSE 事件上限 256 KiB。每次等待下一个可输出事件或终止标记的时限为 120 秒。持续输出的流可以长于两分钟，只有上游注释或被过滤的心跳时等待仍会继续。已开始传输时若遇到解码错误、超限或上游中断，客户端可能已收到 `200`，但收不到 `[DONE]`。背压、缓冲和计量边界见[模型长流](../04-modules/02-streaming.md)。

### 4、生成向量

`POST /v1/embeddings` 只选择 `openai` 协议的部署，输入包含 `model` 和 `input`，不支持流式传输。以下请求需要另行配置名为 `embedding` 的向量模型。按 `data[].index` 对应原始输入，从 `data[].embedding` 读取结果。上游仅报告输入用量时，网关统计将输出用量记为 0，响应中的 `usage` 仍可省略 `completion_tokens`。

```json
{"model":"embedding","input":["反向代理","静态网站"]}
```

### 5、通过 Responses 提交无状态请求

`POST /v1/responses` 接受文本输入，支持普通文本、按格式生成的文本和应用侧函数调用。先将一个支持该接口的模型用 `task=responses` 部署，示例别名为 `text`。每次请求携带本次回答所需的上下文。

```json
{
  "model": "text",
  "input": [{"role": "user", "content": "灰度路由有什么用途？"}],
  "instructions": "用一句中文回答",
  "max_output_tokens": 128,
  "stream": false,
  "store": false
}
```

- `model` 和 `input` 必填。`input` 可以是非空文本或非空消息数组。消息可带 `type=message`，`role` 取 `system`、`developer`、`user`、`assistant`。每项的 `content` 是非空文本，或由 `{"type":"input_text","text":"文本"}` 构成的非空数组。
- 可选参数有字符串 `instructions`、整数 `max_output_tokens`（1 至 4,294,967,295）、`temperature`（0 至 2）、`top_p`（0 至 1）、布尔值 `stream` 和指定输出格式的 `text` 对象。上游模型可施加更严格的限制。
- 启用函数时还可传 `tools`、`tool_choice` 和 `parallel_tool_calls`，在输入数组中追加成对调用与结果。字段限制见本节第 7 项。
- `store` 和 `background` 仅接受 `false`。网关固定向上游发送 `store=false`。其他字段均拒绝，包括 `previous_response_id`、`conversation`。文件、图像、托管工具、后台执行与按 ID 读取历史响应不在此接口范围。

默认返回 JSON。检查 `status` 是否为 `completed`，遇到 `incomplete` 时可读取 `incomplete_details.reason`。遍历 `output` 中的 `message` 项，从 `content` 里分别取 `output_text` 的 `text` 或 `refusal` 的 `refusal`。返回的 `model` 是公开别名，响应和输出项 ID 由网关生成，只供本次调用关联。若 `usage` 非空，可从 `input_tokens` 和 `output_tokens` 读取用量。

设为 `stream=true` 后按 SSE 边界读取具名事件。`event` 对应 `data` 内的 `type`。按 `output_index` 与 `content_index` 分组拼接 `response.output_text.delta` 或 `response.refusal.delta` 的 `delta`，避免重复追加 `.done` 事件中的完整文本。以 `response.completed` 或 `response.incomplete` 中的 `response` 取得终态与用量。该接口不发送 `[DONE]`。

非流式上游 JSON 的读取上限为 8 MiB，流式单个上游事件上限为 256 KiB。终态事件即使再次携带整篇正文也受单事件限制。读取 JSON 和等待下一个事件的时限分别为 120 秒。上游失败、未知事件、超限或提前断流时，客户端可能已经收到 `200`，缺少终止事件应按中断处理。

### 6、指定 Responses 的输出格式

省略 `text` 时请求普通文本。传入时只能包含 `format` 对象，采用 [Responses 的扁平格式](https://developers.openai.com/api/docs/guides/structured-outputs)。不要使用 Chat 的顶层 `response_format`，也不要将 `name` 和 `schema` 放入额外的 `json_schema` 对象。

| `text.format.type` | `format` 中的其他字段 | [部署能力](../03-config/04-ai-capabilities.md) |
|---|---|---|
| `text` | 无 | 普通文本 |
| `json_object` | 无。请在输入或指令中明确要求 JSON | 显式 `jsonObject` |
| `json_schema` | 必填 `name`、`schema`，可选字符串 `description` 和布尔值 `strict` | 显式 `jsonSchema` |

`name` 为 1 至 64 个 ASCII 字母、数字、下划线或短横线。`schema` 必须是非空对象。整个 `format` 对象由网关重新紧凑序列化后最多 65,536 个 UTF-8 字节，外层 `text` 不计入此项。整份输入仍受请求体和 JSON 复杂度限制。网关只校验外层格式，转发显式设置的 `strict`，不补默认值、不读取外部引用、不执行完整的 JSON Schema 验证。

下例需要一个同时显式启用 `jsonSchema` 和 `stream` 的部署。示例用于说明请求格式，未验证任何商业模型是否支持该组合。

```json
{
  "model": "text",
  "input": "请用一句话解释灰度路由。",
  "instructions": "以 JSON 对象返回，summary 为简短中文说明。",
  "text": {
    "format": {
      "type": "json_schema",
      "name": "route_summary",
      "strict": true,
      "schema": {
        "type": "object",
        "properties": {"summary": {"type": "string"}},
        "required": ["summary"],
        "additionalProperties": false
      }
    }
  },
  "stream": true,
  "store": false
}
```

结构化回答仍放在 `output_text` 的字符串中。客户端应当保留本次请求的 Schema，网关不会在响应中转发上游的格式定义。

1. 流式读取时先解析事件的 JSON 外层。单段 `delta` 可能只含半个字段名或一段转义序列，不要逐段将其当作完整业务对象。
2. 收到 `response.completed` 后读取终态 `response.output`，或使用按序收齐的增量。两份内容不要重复拼接。非流式请求检查 `status=completed`。
3. 遇到拒答、截断、缺失终态或传输错误时停止处理业务结果。正常完成后仍应按本地字节预算解析完整文本，再校验字段、类型与业务规则。

通过入口准入、模型授权、任务和来源检查后，格式额外字段、错误类型或格式对象过大返回 `400 unsupported_request`。格式有效但没有同一部署具备本次全部能力时，返回 `400 capability_unavailable`。两者都不占部署额度，已发生的调用方准入仍计数。若整个请求超出正文或结构预算，可能先收到 `413`。

### 7、让应用接收函数调用并回传结果

GatePine 采用 [OpenAI Responses v1 的函数字段](https://developers.openai.com/api/docs/guides/function-calling)，每次回答至多一个函数调用。模型给出名称和参数。**只有应用能决定是否执行函数。** 网关不访问工具服务，不运行代码，不保存历史。需回传推理项、引用远端会话或调用托管工具的模型不适用。返回的 `reasoning` 只保留空摘要以维持输出项索引。

下例假设别名 `text` 下至少一个部署显式启用 `tools`。第一轮询问图书馆开放时间，指定一个由应用提供的只读函数。

```json
{
  "model": "text",
  "input": "东馆今天几点开门？",
  "instructions": "先查阅当天馆舍信息。",
  "tools": [{
    "type": "function",
    "name": "opening_hours",
    "parameters": {
      "type": "object",
      "properties": {"branch": {"type": "string"}},
      "required": ["branch"],
      "additionalProperties": false
    }
  }],
  "tool_choice": {"type": "function", "name": "opening_hours"},
  "parallel_tool_calls": false
}
```

| 参数 | 允许值与省略行为 |
|---|---|
| `tools` | 1 至 16 个扁平的 `type=function` 对象。每项必填唯一的 `name` 和对象型 `parameters`，可选字符串 `description` 和布尔值 `strict`。名称规则同格式名。网关允许 `parameters={}`，仅检查外层结构，不校验参数是否满足这份 Schema |
| `tool_choice` | 有定义时省略按 `auto` 处理。还可选 `none`、`required` 或仅含 `type=function` 和已声明 `name` 的对象。选择 `none` 禁止产生新调用。按要求必须调用时，完整答复里只有明确的非空白拒答才允许缺少函数项 |
| `parallel_tool_calls` | 有定义时省略或填 `false`，回源固定为 `false`。无定义时不能传此字段或 `tool_choice` |

收到 JSON 后检查 `status=completed`，遍历 `output` 找到 `type=function_call` 项，确认其 `status=completed`。项内另有 `id`、`call_id`、`name` 和 JSON 字符串 `arguments`。解析后应核对该名称、参数类型、业务权限和操作是否重复。拒答、截断、缺失终态或校验失败时不要执行。响应里的 `tools` 只保留按声明顺序排列的类型和名称，`tool_choice` 表示实际选择。未声明函数时两者分别为 `[]` 和 `"none"`。客户端应自行保留完整定义。

第二轮重传定义和所需上下文，按顺序追加调用项与结果项。示例调用标识和结果为合成数据，实际使用时请替换成第一轮的对应值和应用查询结果。

```json
{
  "model": "text",
  "instructions": "根据查询结果，用一句中文回答。",
  "input": [
    {"role": "user", "content": "东馆今天几点开门？"},
    {
      "type": "function_call",
      "name": "opening_hours",
      "call_id": "call_0123456789abcdef0123456789abcdef_0",
      "arguments": "{\"branch\":\"东馆\"}"
    },
    {
      "type": "function_call_output",
      "call_id": "call_0123456789abcdef0123456789abcdef_0",
      "output": "今日 09:00 至 17:00 开放"
    }
  ],
  "tools": [{
    "type": "function",
    "name": "opening_hours",
    "parameters": {
      "type": "object",
      "properties": {"branch": {"type": "string"}},
      "required": ["branch"],
      "additionalProperties": false
    }
  }],
  "tool_choice": "none"
}
```

- 最多 16 对历史，函数名须在本次定义中。每个 `function_call` 紧跟一个相同 `call_id` 的 `function_call_output`，不同对的标识不可重复。前者可附原 `id` 及 `status=completed`，后者只接受示例中的三个字段，`output` 可为空字符串。
- `call_id` 为 `call_<32 位小写十六进制>_<输出索引>`。索引是 0 至 4,294,967,295 的十进制整数，不加前导零。可选的 `id` 使用 `fc_` 加同一后缀。每次回源都移除历史 `id`、`status`，为每对生成新的共同 `call_id`。标识仅作关联，不能证明历史真实性或授予执行权限。
- 第二轮仍需 `tools` 能力。若同时指定 `stream=true`、`text.format.type=json_schema`，同一部署还须具备 `stream`、`jsonSchema`。两轮分别占用请求额度，重复历史可能再次计入输入用量。网关没有代付函数费用或执行事务去重的能力。

### 8、读取流式函数参数

按 [Responses v1 流式事件](https://developers.openai.com/api/reference/resources/responses/streaming-events)读取。每个事件都有 `type` 和网关生成的 `sequence_number`。下表只列成功函数回合的相关事件。文本和拒答仍按本节第 5 项处理。

| 顺序 | 事件与处理 |
|---|---|
| 1 | `response.output_item.added` 的 `item.type=function_call` 给出本地 `item.id`、`call_id`、名称和空参数。保存本次 `output_index` |
| 2 | `response.function_call_arguments.delta` 按 `output_index` 与 `item_id` 关联，每次追加 `delta` 字符串。片段可能停在转义序列中间 |
| 3 | `response.function_call_arguments.done` 带名称 `name` 和完整 `arguments`。核对快照，不重复拼接。此时不要执行函数 |
| 4 | `response.output_item.done` 给出完整函数项。调用方仍需等待响应终态 |
| 5 | 仅当 `response.completed` 到达后才检查最终 `response.output` 并决定是否执行。若以 `response.incomplete` 结束，函数项标为 `incomplete`，可能缺少第 3 或 4 步 |

上游需提供一致的函数项 ID、调用 ID、名称和显式索引。两种上游标识各限 1 至 128 个 UTF-8 字节，不能仅有空白或含控制字符。函数参数完成事件可省略名称，网关补全。每条工具流最多维护一项调用状态，用字节计数和增量摘要核对完整参数。第二个调用、未声明名称、错序、快照不一致或缺少正常终态均视为协议错误。非流式响应投影失败返回 `502 invalid_provider_response`。已开始的流遇错会中断，不补写成功终态，不切换部署重放。

### 9、核对 Responses 的资源上限

下表按 UTF-8 字节计量。结构计数只统计 JSON 字符串外的 `{`、`[` 和 `,`。参数字符串内的 JSON 对象解码后另行计数。

| 对象 | 体积 | 结构计数或时限 |
|---|---|---|
| 整份请求 | 2 MiB，策略可进一步限制 | 65,536，上传 15 秒 |
| 每个函数定义、每个 `text.format` 对象 | 各自紧凑序列化后 64 KiB | 同时受请求总限制 |
| 每次调用的 `arguments` | 解码后 64 KiB，增量累计同限 | 16,384，完成时须为 JSON 对象 |
| 每份历史结果 `output` | 解码后 128 KiB | 文本，受请求总限制 |
| 非流式上游 JSON | 8 MiB | 262,144，读取 120 秒 |
| 单个上游 SSE 事件 | 256 KiB，含终态快照 | 16,384，每次等待下一条可输出事件或终态 120 秒 |

声明、选择、配对或单项输入预算不符合要求会返回 `400 unsupported_request`。整份请求超限可先收到 `413`。单次增量合规不保证最终快照能装进一个事件。上游未报告用量时保留未知。取消或流中断时不从片段估算费用。

## 三、区分错误与重试边界

客户端先检查 HTTP 状态和响应类型。AI 模块生成的错误使用下列 JSON 结构，入口路由或策略拒绝时可能没有正文。上游错误以 `provider_error` 返回，不回传上游原始错误内容。

```json
{"error":{"type":"invalid_request_error","code":"model_unavailable","message":"Not Found"}}
```

| HTTP 状态或错误码 | 如何处理 |
|---|---|
| `400`、`431` | `400` 时去除查询参数，核对 JSON、消息数组、模型能力和所选协议。`400 model_unavailable` 表示该别名下允许访问的部署均不支持当前任务。`capability_unavailable` 表示没有符合本次能力组合的候选，未向模型发包。`unsupported_request` 表示参数无法转换。可信代理缺失或错误的来源链也会触发 `400`，超过 16 项或累计 1024 字节时触发 `431` |
| `401`、`403` | 检查业务密钥头是否唯一、来源是否被策略拒绝。`403 model_forbidden` 表示调用方未获该别名授权。`403 model_unavailable` 表示该别名下的全部目标服务均拒绝本次来源 IP。若错误码为 `provider_error`，由运维人员核查供应商侧返回的状态 |
| `404`、`405` | 检查监听、域名、前缀、方法和路径。`404 model_unavailable` 表示别名不在该路由内 |
| `408`、`413`、`415` | 检查正文上传时间、体积、结构复杂度、媒体类型和压缩设置 |
| `429` | 调用方并发已满时 `Retry-After` 为 1 秒，调用方 RPM 或 TPM 达限时为窗口剩余秒数向上取整。`gateway_busy` 表示全局 AI 并发已满，`target_unavailable` 表示部署当前无法接收请求。策略、插件和上游也可能限流，未提供等待时间时降低并发并退避 |
| `502`、`504` | 核对连接、超时、响应媒体类型和返回格式。`invalid_provider_response` 表示网关无法接受或转换上游响应。等待非流式 JSON 正文超时可能收到 `502`。已经开始发送的 SSE 可能提前结束，日志记录 `504 idle_timeout` |
| `503` | `service_busy` 表示服务并发已满，网关不会因此切换部署。无正文时检查策略是否有可用的业务密钥、提交值是否同时归属多个调用方、本机授权插件是否可用及有剩余容量。`provider_unavailable` 时优先核对供应商密钥及其绑定的源地址 |

能力不匹配、冷却、并发已满、每分钟请求数或已上报 Token 用量达限的部署会被跳过。参数无法转换时可继续尝试其他候选协议。以上筛选不消耗部署的请求额度，已开始的流不会因用量达限而被中断。若路由已开启 `requestId`，可让运维人员在 `ai.recent` 按响应中的请求 ID 查询部署决策，再对照访问日志确认流终态。

部署选定后，如果首次回源前即遇到服务并发已满或没有可用节点，网关返回 `503`。查看近期日志的 `reason` 区分 `service_busy` 与 `no_healthy`。两者均不消耗该部署的请求额度，不触发部署冷却或切换，调用方仍计一次请求。

一次请求最多向三个部署发起尝试。发往上游后，只有上游明确返回 `429` 或 `503`、还有候选且尚未开始向客户端输出时，网关才会切换部署。网关用供应商返回的单个 `Retry-After` 十进制秒值控制部署冷却，范围为 1 至 300 秒，无效或缺失时按 10 秒处理。连接失败、超时和响应解析失败不自动重放。调用方在连接中断后也不能假设上游尚未执行，应先核对请求结果和[部署统计](./01-management-api.md)。

## 四、核对响应事件契约

`response.output_text.delta` 与 `response.output_text.done` 总带空数组 `logprobs`。拒绝和函数参数事件没有这个字段。对接时按事件类型解析，只有终态能代表整条流结束。

在独立虚拟环境中运行以下回环检查。它启动临时网关和替身上游，核对文本、拒绝、截断以及单次函数回复的事件与对外契约。测试依赖仅安装在开发环境，生产镜像不需要 Python。使用启动测试实例所需的本机回环权限。

```bash
python3.12 -m venv work/api-check
work/api-check/bin/python -m pip install --only-binary=:all: PyYAML==6.0.3 jsonschema==4.25.1
work/api-check/bin/python -B scripts/check-responses.py --binary target/debug/gatepine
```
