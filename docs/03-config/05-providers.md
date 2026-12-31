# 模型供应商预设与兼容验证清单

> **对应代码**
> - `web/src/components/ai/presets.ts` — 控制台预设、区域初值与服务生成
> - `src/ai/adapters.rs`、`src/ai/responses.rs` — 聊天、向量和无状态 Responses 请求转换
> - `scripts/provider_matrix.py`、`tests/test_provider_matrix.py` — 预设路径、适配器和计量回环验证
> - `tests/test_responses_format.py`、`tests/test_responses_tools.py` — 另行验证格式、函数与结果回传
>
> **维护提示** — 新增预设、改动基础路径、任务或能力时更新表格，运行回环和预设一致性测试。模型升级、区域或套餐变化后重新记录账号联调
> **最后验证** — 2027-01-01，核对预设和供应商公开资料。macOS ARM64 隔离回环通过 41 个用例，真实模型账号均未测

## 一、按证据选择部署

控制台预设可填入服务和部署的初值。[模型部署](./03-ai-gateway.md)说明如何绑定上游地址、密钥和业务别名。[能力声明](./04-ai-capabilities.md)控制候选筛选。只有实际验证过的任务和参数才适合对外承诺。

| 证据 | 能确认的范围 | 仍需核对 |
|---|---|---|
| 预设与官方资料 | 表单默认主机、区域、适配器、基础路径 | 本账号授权、模型是否存在和可用、厂商是否接受全部字段 |
| 本地回环 | 隔离的 GatePine 进程访问模拟上游，检查请求路径、认证头、字段转换和响应计量 | 公网 DNS、证书、地域网络、供应商限流、实际推理、计费 |
| 真实账号 | 指定日期、区域、账号权限和确切模型下，逐项验证成功的功能 | 其他地区、版本、套餐、未测功能 |

## 二、预设与区域

下表的地址用于核对配置，均按 HTTPS 443 理解。回环时只复用适配器和路径，所有地址换为同一台机器的回环地址。表中的示例模型取自表单，空白项用“自填”标明。带有 `latest` 或其他可变别名的名称无法固定具体模型版本。

| 预设及官方资料 | 主机 | 基础路径 | 示例模型或接入点 | 适配器 |
|---|---|---|---|---|
| [DeepSeek](https://api-docs.deepseek.com/) | `api.deepseek.com` | `/` | `deepseek-flash` | openai |
| [阿里云百炼 · 北京](https://help.aliyun.com/zh/model-studio/compatibility-of-openai-with-dashscope) | `{WorkspaceId}.cn-beijing.maas.aliyuncs.com` | `/compatible-mode/v1` | `qwen-plus` | openai |
| [火山方舟 · 北京](https://docs.volcengine.com/docs/ark/compatible-with-openai-sdk?lang=zh) | `ark.cn-beijing.volces.com` | `/api/v3` | 自填接入点或模型 | openai |
| [智谱 GLM](https://docs.bigmodel.cn/cn/guide/start/quick-start) | `open.bigmodel.cn` | `/api/paas/v4` | `glm-5.4` | openai |
| [Kimi · 中国](https://platform.kimi.com/docs/api/chat) | `api.moonshot.cn` | `/v1` | `kimi-k3.2-flash` | openai |
| [硅基流动 · 中国](https://docs.siliconflow.cn/docs/api/chat-completions-post) | `api.siliconflow.cn` | `/v1` | 自填 | openai |
| [百度千帆](https://cloud.baidu.com/doc/qianfan-api/s/wmwbl48n4) | `qianfan.baidubce.com` | `/v2` | 自填 | openai |
| [MiniMax · 国际站](https://platform.minimax.io/docs/api-reference/text-openai-api) | `api.minimax.io` | `/v1` | 自填 | openai |
| [OpenAI](https://developers.openai.com/api/reference/resources/chat/subresources/completions/methods/create/) | `api.openai.com` | `/v1` | 自填 | openai |
| [Anthropic](https://platform.claude.com/docs/en/api/messages/create) | `api.anthropic.com` | `/v1` | 自填 | anthropic |
| [Google Gemini](https://aistudio.google.com/api-reference/generate-content) | `generativelanguage.googleapis.com` | `/v1beta` | 自填 | gemini |
| [Mistral](https://docs.mistral.ai/api/endpoint/chat) | `api.mistral.ai` | `/v1` | `mistral-small-latest` | openai |
| [Groq](https://console.groq.com/docs/openai) | `api.groq.com` | `/openai/v1` | 自填 | openai |
| [OpenRouter](https://openrouter.ai/docs/api/api-reference/chat/create-a-chat-completion) | `openrouter.ai` | `/api/v1` | 自填 | openai |
| [Together AI](https://docs.together.ai/docs/administration/api-keys) | `api.together.ai` | `/v1` | 自填 | openai |
| [Fireworks AI](https://docs.fireworks.ai/getting-started/quickstart) | `api.fireworks.ai` | `/inference/v1` | 自填 | openai |

- DeepSeek 根路径要明确填写 `/`。省略 `basePath` 会让 `openai` 适配器使用 `/v1`。
- 北京百炼在主机名前填实际工作空间 ID。变更区域要一起核对主机和凭据绑定。Gemini 使用生成内容接口，不能直接填入 Interactions 端点。
- Mistral 预设指向原生聊天路径。官方另列 [OpenAI 兼容预览](https://docs.mistral.ai/inference/conversations/chat-completion)，基础路径为 `/openai/v1`。评估兼容预览时单独建立部署并核对参数及错误格式，两个入口的结果分开记录。

## 三、回环任务与用量

在仓库根目录使用 Python 3.9 及以上版本。需要已构建的网关和仓库内的测试替身。不需要供应商账号、外部数据库、模型服务或容器管理权限。

```bash
python3 -B scripts/provider_matrix.py --binary target/release/gatepine
python3 -B scripts/provider_matrix.py --binary target/release/gatepine --preset bailian
GATEPINE_TEST_BINARY=target/release/gatepine python3 -B -m unittest discover -s tests -p test_provider_matrix.py
```

脚本临时启动一个空数据目录的网关和一个模拟供应商。业务客户端、管理接口和上游仅使用 `127.0.0.1`。网关使用随机生成的本地凭据。可指定一个预设 ID 缩小范围，不能通过参数传入厂商地址、模型或令牌。测试结束关闭进程并移除临时目录。预设一致性测试额外需要 Node.js 24 和控制台源码。

| 验收范围 | 请求与判定 |
|---|---|
| 全部 16 个预设的聊天路径 | 逐一测试 JSON 与带用量的 SSE。核对认证头、方法路径、上游模型、客户端别名、分片内容、终态和统计。相同适配器使用同一种协议替身 |
| 三个基础适配器的 Chat 工具回合 | 在 `openai`、`anthropic`、`gemini` 预设各发一次工具声明，接收函数调用后回送合成结果，核对调用标识与参数。Gemini 额外核对思考签名。全程无外部工具执行 |
| 三个基础适配器的 Chat 结构化输出 | 逐一核对同一 JSON Schema 的上游字段及返回对象。OpenAI 和 Anthropic 使用严格模式，Gemini 使用非严格模式。不推断其他模型的约束支持度 |
| OpenAI 的单独任务部署 | [向量](https://developers.openai.com/api/reference/resources/embeddings/methods/create/)检查维度、别名和用量。[Responses](https://developers.openai.com/api/reference/resources/responses/methods/create)检查无状态文本、禁用存储、JSON 及 SSE 的完成事件和用量 |

完整运行共 41 个用例、44 次业务请求。每个工具回合用两次请求。模拟上游合计上报 260 个输入 Token 和 86 个输出 Token，结果记录在 `fixtureUsage`，不能据此推算模型真实成本。

Responses 的 `text.format` 和函数回合使用[独立回环用例](./04-ai-capabilities.md)，不计入上述 41 项。分别检查结构化文本、函数选择、参数分片、跨请求标识重写、结果回传与终态用量。Chat 预设通过不能推断同一模型也支持 Responses。

标准输出为单个 JSON 摘要，`scope=loopback`、`liveRequests=0`。逐项列出预设、任务、功能和通过状态，并核对每个部署的完成数、上报用量及活动数。每次运行保存 UTC 时间和二进制摘要，便于区分构建。报告不包含凭据、宿主机路径、请求正文、响应正文或原始日志。失败时返回非零，按 `phase`、失败项和 `error` 定位。用相同构建重跑该预设，配合[业务 API 约定](../10-developer-api/03-ai-api.md)核对。未得到完整通过结果前保留未测或失败状态。

## 四、真实账号验收记录

截至 2027-01-01，以上 16 个预设的真实端点均未联调。下列首批记录用于明确复核范围，未测不表示失败或不支持。每项只记录可复现的实际结果。不同模型或区域另增一行。

| 供应商与区域 | 模型版本 | 任务 | JSON | SSE | 工具往返 | 结构化 | 用量 | 联调日期 |
|---|---|---|---|---|---|---|---|---|
| DeepSeek | 待选择 | chat | 未测 | 未测 | 未测 | 未测 | 未测 | — |
| 百炼北京 | 待选择 | chat | 未测 | 未测 | 未测 | 未测 | 未测 | — |
| OpenAI | 待选择 | chat | 未测 | 未测 | 未测 | 未测 | 未测 | — |
| Anthropic | 待选择 | chat | 未测 | 未测 | 未测 | 未测 | 未测 | — |
| Google Gemini | 待选择 | chat | 未测 | 未测 | 未测 | 未测 | 未测 | — |
| OpenAI | 待选择 | embeddings | 未测 | 不适用 | 不适用 | 不适用 | 未测 | — |
| OpenAI | 待选择 | responses | 未测 | 未测 | 未测 | 未测 | 未测 | — |

为兼容端点启用 Responses 的 `tools` 前，用一个无副作用的函数定义和合成结果验证两轮独立请求。第一轮分别检查 JSON 和 SSE 的函数名、参数和终态，第二轮带回原始定义、文本和成对结果，设置 `tool_choice=none`。再单独验证与 `text.format`、`stream` 的组合。若模型[要求回传推理项](https://developers.openai.com/api/docs/guides/function-calling)或依赖服务端会话，当前无状态接口无法提供该上下文，不应给该部署启用函数往返。

实际联调应事先确认账号、地域、允许调用的模型与费用上限。给单一部署设置独立别名，关闭故障转移，按任务逐项验证，区分供应商未上报、已上报零值和网关未解析。只记录公开模型标识、区域、日期、网关版本、参数范围、状态和脱敏错误类别。不要把工作空间 ID、部署私有地址、原始请求、响应或真实密钥写入仓库。替换模型、预设路径或认证方式后，原记录保留日期并重新核验。
