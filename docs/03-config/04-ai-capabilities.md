# 模型能力筛选与部署用量诊断

> **对应代码**
> - `src/ai.rs` — 路由、任务、候选与重试顺序
> - `src/ai/validation.rs`、`src/ai/capabilities.rs` — 部署能力声明与组合匹配
> - `src/ai/responses.rs`、`src/ai/responses/tools.rs`、`src/ai/responses/history.rs` — 无状态请求、格式、函数定义和结果配对
> - `src/ai/stats.rs` — 冷却、配额、终态用量和调度记录
> - `tests/test_responses_format.py`、`tests/test_responses_tools.py` — 结构化请求、函数往返、能力组合、用量与长流换版
>
> **维护提示** — 改动模型协议、请求字段、调度次序、配额窗口或错误码时同步校验与回环用例
> **最后验证** — 2027-01-01，按代码和 OpenAPI 静态核对，真实模型与地区差异需按部署验证

## 一、让一个别名下的部署按能力分工

在[模型部署](./03-ai-gateway.md)的 `aiTargets[]` 中逐个声明 `capabilities`。省略或填 `null` 时使用各任务的默认能力。Chat 由协议适配器判断参数能否转换，Responses 默认仅处理普通文本和文本流。填 `[]` 则关闭下表六种可选能力，仍可接受基础非流式请求。业务需要严格分流时，给同一别名下的**每个**部署显式声明能力。

假设已有一个对话别名 `assistant`。把两个部署都设为 `task=chat`，按下表修改草案，再预览并发布。

| 部署 | priority | capabilities |
|---|---|---|
| text-local | 0 | `[]` |
| tools-remote | 1 | `["tools","vision","stream","streamUsage"]` |

普通文本优先命中 text-local。携带工具定义或工具结果时只会选择 tools-remote。该部署已满时会返回限流结果，工具请求不会降级到 text-local。需要 JSON Schema 的请求在本例中会收到 `400 capability_unavailable`，没有向任一部署发包。需要撤销限制时删除对应字段并重新预览，或回滚至此前版本。

| 名称 | 请求特征 |
|---|---|
| `tools` | Chat 中的工具或函数定义、选择参数、调用记录，以及工具或函数结果消息。Responses 中的函数定义，包括带历史结果或 `tool_choice=none` 的请求 |
| `vision` | Chat 消息的图像内容块，例如 `type=image_url` |
| `jsonObject` | Chat 的 `response_format.type=json_object` 或 Responses 的 `text.format.type=json_object` |
| `jsonSchema` | Chat 的 `response_format.type=json_schema` 或 Responses 的 `text.format.type=json_schema` |
| `stream` | `stream=true` |
| `streamUsage` | Chat 显式要求 `stream_options.include_usage=true`，部署必须同时声明 `stream` |

名称区分大小写，拒绝重复与未知项。下表是 **GatePine 适配范围**，用于校验发布。声明只参与调度，不能开启适配器不支持的协议，也不能代替模型侧的参数校验、调用方鉴权或内容审查。未列入表中的供应商扩展字段仍由协议适配器处理。

| 任务 | 允许声明的范围 |
|---|---|
| `chat` 或省略任务，OpenAI 兼容、Gemini | 六项均可。省略任务的 OpenAI 兼容部署仍可接受非流式向量任务 |
| `chat` 或省略任务，Anthropic | 除 `jsonObject` 外均可。需要指定结构时使用 `jsonSchema` |
| `responses` | 仅 OpenAI 兼容协议，允许 `tools`、`stream`、`jsonObject`、`jsonSchema`。用量来自终态，不能声明 `streamUsage` 或 `vision` |
| `embeddings` | 仅 OpenAI 兼容协议，可省略或填 `[]` |

对于 [Responses](../10-developer-api/03-ai-api.md)，下表按**单个部署**判断。启用 `jsonSchema` 不会自动启用 `jsonObject`。

| `capabilities` | 普通文本 | 普通文本流 | JSON 对象 | JSON Schema | 函数 | 函数 + 流式 JSON Schema |
|---|---|---|---|---|---|---|
| 省略、`null` 或 `["stream"]` | 是 | 是 | 否 | 否 | 否 | 否 |
| `[]` | 是 | 否 | 否 | 否 | 否 | 否 |
| `["jsonObject","jsonSchema"]` | 是 | 否 | 是 | 是 | 否 | 否 |
| `["stream","jsonSchema"]` | 是 | 是 | 否 | 是 | 否 | 否 |
| `["tools"]` | 是 | 否 | 否 | 否 | 是 | 否 |
| `["tools","stream","jsonSchema"]` | 是 | 是 | 否 | 是 | 是 | 是 |

表中未写“流”的列按非流式请求判断。流式 JSON 对象需在同一部署启用 `jsonObject` 和 `stream`。若所有候选恰好如上表，非流式 JSON 对象请求可用，流式 JSON 对象请求返回 `400 capability_unavailable`。网关不会删掉流式要求再尝试。发布前可在[别名调度](../11-hosts/07-ai-dashboard.md)选择任务和能力组合，核对符合要求的部署。

Responses 每次最多输出一个函数调用。历史结果仅在本次重传对应函数定义时有效。即使设置 `tool_choice=none`，仍需匹配 `tools`。函数、格式与历史先在本地校验，再筛选候选。无效声明、错误配对或并行调用要求返回 `400 unsupported_request`，不占用部署额度。能力声明本身不会让网关执行函数。

先校验调用方模型授权、路由、服务来源与任务。Responses 的格式参数先做本地校验，再按能力筛选。候选必须同时具备所有所需能力，然后才按优先级和权重抽取。未匹配能力的部署不读取供应商凭据、不计入限额或实际尝试次数。已选部署仍须能完成协议转换。例如 Anthropic 和 Gemini 的图片格式及 JSON Schema 细节受适配器限制。转换失败且无其他兼容部署时可能返回 `400 unsupported_request`。

上游模型和 API 版本也会影响参数支持。核对 [OpenAI Chat Completions](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create/)、[Claude 结构化输出](https://platform.claude.com/docs/en/build-with-claude/structured-outputs)或 [Gemini 结构化输出](https://ai.google.dev/gemini-api/docs/structured-output)后，仍需在自己的端点验证。建议记录供应商、区域、模型版本、日期和测试结果。回环替身只能验证本地筛选和转换。

## 二、判断限流来源与用量可信程度

使用具备 `metrics:read` 权限的身份读取 `GET /admin/v1/metrics`。部署维度在 `ai.targets[]`。同一次业务请求发生上游切换时，实际尝试的部署分别计数。统计驻留在进程中。调整能力和权重保留同一后端的窗口，替换后端、删除部署再添加或重启进程会重置相应状态。

| 字段 | 统计口径 |
|---|---|
| `limitedReasons` | 与 `limited` 同口径的部署跳过数。一次只记一个主因，依次判断 `rpm`、`tpm`、`concurrency`、`cooldown`。前两者之和为 `quotaLimited` |
| `serviceBusy`、`noHealthy` | 服务已满或没有可选节点，尚未发起回源。单独统计，退回这次部署的在途和请求额度 |
| `usageSamples`、`usageUnknown` | 已终态且用量已知、已终态但用量未知的次数。成功且明确报告的零值属于已知，错误与取消属于未知 |
| `usageCoverage` | 已知次数除以所有终态尝试数（`requests - active`），范围 0 至 1。分母为零时为 `null` |
| `usageMissing` | 未知用量中，成功结束但没有完整用量的次数 |
| `usageLate` | 已知用量中，收到时准入窗口已经结束的次数。仍记入累计输入输出量，不能追扣下一窗口 |
| `windowExcessTokens` | 当前窗口已知用量超过本部署当前 TPM 的部分。未启用 TPM 或窗口已结束时为 0 |
| `cancelled` | 在途请求取消次数，计入错误。上游主动返回 HTTP 499 不算本地取消 |

窗口从首次准入开始，持续 60 秒。假设 TPM 为 100，已有两条在途流分别成功报告 60 个 Token，本窗口会显示 120 个 Token，超出 20。此后拒绝新的部署准入，既有流仍可完成。迟到或缺失用量都会使软上限与真实成本存在差异。这组数据不能单独用于扣费或资金对账。

## 三、追踪一次部署选择

在 AI 路由启用 `requestId`。取得响应的 `X-Request-Id` 后，在管理指标的 `ai.recent[]` 按 `requestId` 查找。这里最多保留最近 64 条包含部署决策的记录，新记录在前。每条含当时的 `route`、`revision` 和按顺序排列的 `events`，最多展示 5 次跳过和 3 次尝试。超过上限的跳过记录数见 `omitted`。未启用请求 ID、未进入部署筛选或已经被覆盖时可能查不到记录。

每个事件只展示部署 `id`、`reason`、适用的 `status` 和 `cooldownSeconds`。不记录凭据、模型输入输出或上游响应正文。上游返回响应头不代表 SSE 已完整结束，按同一请求 ID 关联访问日志查看最终结果。

| 原因 | 排查方向 |
|---|---|
| `capability`、`unsupported` | 前者表示部署缺少必需能力。后者表示接口参数不受支持，例如 Responses 的 `text.format` 有未知字段，或参数无法转换为该上游协议 |
| `credentials`、`changed` | 供应商凭据或绑定地址不可用，或部署已换版 |
| `rpm`、`tpm`、`concurrency`、`cooldown` | 查看部署额度、活动请求和冷却剩余时间 |
| `service_busy`、`no_healthy` | 核对上游服务并发限制、节点健康和维护状态 |
| `provider_response`、`provider_error`、`transport_error` | 上游成功响应头、上游非成功状态、网关与上游通信失败 |

例如首个部署返回 429，第二个返回 200，记录中会有两次尝试。第一条带冷却秒数。后续新请求如果遇到冷却中的部署，可以看到跳过原因。整个流程仍然只算一次入口请求。

## 四、回归入口

Rust 单元用例覆盖能力组合、并发额度、跨窗、丢弃与有界历史。协议回环用例使用隔离实例、临时凭据和本机替身，执行前先构建控制台与网关。

```bash
cargo test --locked ai::
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -m unittest discover -s tests -p 'test_ai*.py'
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B tests/test_responses_format.py -v
GATEPINE_TEST_BINARY="$PWD/target/debug/gatepine" python3 -B tests/test_responses_tools.py -v
```

最后两条命令单独检查 Responses 的结构化回答和函数往返。重点核对未声明能力的旧部署不会收到扩展请求、向下一候选切换后保留格式、历史标识成对重写、分片与终态一致、发布新配置不打断旧流，以及取消后归还名额。用例不连接商业供应商。
